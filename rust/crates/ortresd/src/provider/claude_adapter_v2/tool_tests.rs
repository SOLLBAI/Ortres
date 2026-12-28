//! Tool calls, plans, task lists, goals and mod panes: the cases of `ClaudeAdapterV2.test.ts`
//! named in each comment.

use std::path::{Path, PathBuf};
use std::time::Duration;

use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::test_harness::*;

async fn started(text: &str) -> Harness {
    start_with(Options::default(), text).await
}

fn stamped(harness: &Harness, frame: Value, prompt: usize) -> Value {
    let uuid = harness.offered()[prompt]["uuid"].clone();
    with(frame, json!({ "user_message_uuid": uuid }))
}

fn with_policy(turn: Value, runtime_mode: &str) -> Value {
    with(
        turn,
        json!({ "runtimePolicy": { "runtimeMode": runtime_mode } }),
    )
}

fn field(values: &[Value], name: &str) -> Vec<Value> {
    values.iter().map(|value| value[name].clone()).collect()
}

fn assistant_texts(harness: &Harness) -> Vec<Value> {
    harness
        .events_of("message.updated")
        .iter()
        .map(|event| &event["message"])
        .filter(|message| message["role"] == "assistant")
        .map(|message| message["text"].clone())
        .collect()
}

// 6723 "keeps late MCP display metadata with %j" (3 cases)
#[tokio::test(start_paused = true)]
async fn keeps_display_metadata_that_arrives_after_the_start() {
    const CALL: &str = "weather-call";
    const TOOL: &str = "mcp__weather__get_weather";
    for (is_error, title) in [
        (false, Some("Check weather")),
        (true, Some("Check weather")),
        (false, None),
    ] {
        let harness = started("Check the weather").await;
        let input = json!({ "city": "Berlin" });
        harness.ask_tool(CALL, TOOL, input.clone(), json!({})).await;
        let card = harness.open_card();
        harness
            .respond(&card, json!({ "decision": "accept" }))
            .await
            .unwrap();
        let mut meta = json!({
            "id": CALL,
            "server_display_name": "Weather",
            "icon_url": "https://example.com/weather.png",
        });
        if let Some(title) = title {
            meta["display_name"] = json!(title);
        }
        let call = tool_frame(CALL, TOOL, input.clone());
        harness
            .offer(with(call, json!({ "tool_use_meta": [meta] })))
            .await;
        let mut result = results_frame(
            "weather-result",
            json!([{
                "type": "tool_result",
                "tool_use_id": CALL,
                "content": [
                    { "type": "text", "text": "Weather result" },
                    { "type": "image", "source": {
                        "type": "base64", "media_type": "image/png", "data": "iVBORw0KGgo=",
                    } },
                ],
                "is_error": is_error,
            }]),
        );
        if title.is_none() {
            result["tool_use_result"] = json!({ "screenshot": { "mimeType": "image/png" } });
        }
        harness.offer(result).await;
        harness.finish("weather-terminal").await;
        let items = harness.items("dynamic_tool");
        let settled = if is_error { "failed" } else { "completed" };
        assert_eq!(field(&items, "status"), ["running", "running", settled]);
        assert_eq!(items[0]["title"], Value::Null);
        let icon = json!({ "_tag": "themed-logo", "logoUrl": "https://example.com/weather.png" });
        for item in &items[1..] {
            assert_eq!(item["title"], title.unwrap_or("get weather"));
            assert_eq!(item["toolIcon"], icon);
            assert_eq!(
                item["toolSource"],
                json!({
                    "key": "mcp:weather", "name": "Weather", "kind": "integration", "icon": icon,
                })
            );
            assert_eq!(item["input"], input);
        }
        assert_eq!(latest(items.clone()).len(), 1);
        assert!(items[2]["output"].to_string().contains("iVBORw0KGgo="));
    }
}

// 7974 "settles an advisor call from its result content: $status" (2 cases)
#[tokio::test(start_paused = true)]
async fn settles_an_advisor_call_from_its_result() {
    let failed = json!({ "type": "advisor_tool_result_error", "error_code": "overloaded" });
    let answered = json!({ "type": "advisor_result", "text": "Looks right." });
    for (content, status) in [(failed, "failed"), (answered, "completed")] {
        let harness = started("Check the plan with the advisor").await;
        let id = "srvtoolu_advisor";
        for (uuid, block) in [
            (
                "advisor-call",
                json!({ "type": "server_tool_use", "id": id, "name": "advisor", "input": {} }),
            ),
            (
                "advisor-result",
                json!({ "type": "advisor_tool_result", "tool_use_id": id, "content": content }),
            ),
        ] {
            harness.offer(block_frame(uuid, block)).await;
        }
        harness.finish("advisor-terminal").await;
        let item = harness.items("dynamic_tool").pop().unwrap();
        assert_eq!(item["toolName"], "advisor");
        assert_eq!(item["status"], status);
    }
}

// 9086 "preserves native tool non-execution metadata %s without inferring a denial from text"
// (5 cases)
#[tokio::test(start_paused = true)]
async fn keeps_why_a_tool_never_ran() {
    for kind in [
        Some("cancelled"),
        Some("interrupted"),
        Some("denied"),
        Some("permission_denied"),
        None,
    ] {
        let harness = started("Run the tool.").await;
        let mut frame = results_frame(
            "tool-non-execution",
            json!([
                {
                    "type": "tool_result", "tool_use_id": "tool-error", "is_error": true,
                    "content": "STOP and wait for the user.",
                },
                {
                    "type": "tool_result", "tool_use_id": "tool-ok", "is_error": false,
                    "content": "OK",
                },
            ]),
        );
        if let Some(kind) = kind {
            frame["tool_result_meta"] = json!([
                { "id": "tool-error", "non_execution_kind": kind },
                { "id": "tool-ok", "non_execution_kind": null },
            ]);
        }
        harness.offer(frame).await;
        harness.finish("result-non-execution").await;
        let failed = harness.native_item("tool-error");
        let status = kind
            .filter(|kind| ["cancelled", "interrupted"].contains(kind))
            .unwrap_or("failed");
        assert_eq!(failed["status"], status);
        assert_eq!(
            failed.get("toolNonExecutionKind").cloned(),
            kind.map(|kind| json!(kind))
        );
        let ok = harness.native_item("tool-ok");
        assert_eq!(ok["status"], "completed");
        assert_eq!(ok.get("toolNonExecutionKind"), None);
        let nodes = harness.events_of("node.updated");
        let node = nodes
            .iter()
            .rfind(|event| event["node"]["nativeItemRef"]["nativeId"] == "tool-error")
            .unwrap();
        assert_eq!(node["node"]["status"], status);
    }
}

// 12510 "names the notebook a Claude NotebookEdit changed"
#[tokio::test(start_paused = true)]
async fn names_the_notebook_an_edit_changed() {
    let harness = started("Fix the notebook").await;
    let input = json!({
        "notebook_path": "/workspace/analysis.ipynb",
        "cell_id": "c1",
        "new_source": "print(1)",
    });
    harness
        .offer(tool_frame("notebook", "NotebookEdit", input))
        .await;
    harness
        .offer(tool_result_frame("notebook", json!("Updated cell c1")))
        .await;
    harness.finish("notebook-done").await;
    let item = harness.native_item("notebook");
    assert_eq!(item["type"], "file_change");
    assert_eq!(item["fileName"], "/workspace/analysis.ipynb");
}

// 12599 "keeps a WebFetch snippet valid Unicode when cut"
#[tokio::test(start_paused = true)]
async fn cuts_a_web_fetch_snippet_between_characters() {
    let harness = started("Fetch the page").await;
    let url = "https://acme.test/page";
    let input = json!({ "url": url, "prompt": "Summarize" });
    harness.offer(tool_frame("fetch1", "WebFetch", input)).await;
    let kept = "x".repeat(7999);
    let page = format!("{kept}\u{1F680} page body");
    harness
        .offer(tool_result_frame("fetch1", json!(page)))
        .await;
    harness.finish("fetch-done").await;
    let item = harness.native_item("fetch1");
    assert_eq!(item["type"], "web_search");
    assert_eq!(item["results"], json!([{ "url": url, "snippet": kept }]));
}

// 16691 "stores a Bash result's stdout and stderr as command output"
#[tokio::test(start_paused = true)]
async fn stores_both_streams_of_a_command() {
    let harness = started("Run it.").await;
    harness
        .offer(tool_frame(
            "bash",
            "Bash",
            json!({ "command": "git status" }),
        ))
        .await;
    let result = with(
        tool_result_frame("bash", json!("On branch main")),
        json!({ "tool_use_result": {
            "stdout": "On branch main",
            "stderr": "warning: dirty",
            "interrupted": false,
            "isImage": false,
        } }),
    );
    harness.offer(result).await;
    harness.finish("bash-done").await;
    let item = harness.native_item("bash");
    assert_eq!(item["type"], "command_execution");
    assert_eq!(item["output"], "On branch main\nwarning: dirty");
}

// 16781 "stores the diff panel patch for $case" (3 cases)
#[tokio::test(start_paused = true)]
async fn stores_the_patch_of_a_file_change() {
    let edited = json!({
        "filePath": "/workspace/src/math.ts",
        "oldString": "  return a - b;",
        "newString": "  return a + b;",
        "originalFile": "export function add(a: number, b: number) {\n  return a - b;\n}\n",
        "structuredPatch": [{
            "oldStart": 1, "oldLines": 3, "newStart": 1, "newLines": 3,
            "lines": [
                " export function add(a: number, b: number) {",
                "-  return a - b;",
                "+  return a + b;",
                " }",
            ],
        }],
        "userModified": false,
        "replaceAll": false,
    });
    let created = |path: &str, content: &str| {
        json!({
            "type": "create",
            "filePath": path,
            "content": content,
            "structuredPatch": [],
            "originalFile": null,
            "userModified": false,
        })
    };
    let notes = "# Notes\n\nShip it.\n";
    let cases = [
        (
            "Edit",
            json!({
                "file_path": "/workspace/src/math.ts",
                "old_string": "  return a - b;",
                "new_string": "  return a + b;",
            }),
            edited,
            Some(
                "--- /workspace/src/math.ts\n+++ /workspace/src/math.ts\n@@ -1,3 +1,3 @@\n export function add(a: number, b: number) {\n-  return a - b;\n+  return a + b;\n }\n",
            ),
        ),
        (
            "Write",
            json!({ "file_path": "/workspace/notes.md", "content": notes }),
            created("/workspace/notes.md", notes),
            Some(
                "--- /dev/null\n+++ /workspace/notes.md\n@@ -0,0 +1,3 @@\n+# Notes\n+\n+Ship it.\n",
            ),
        ),
        (
            "Write",
            json!({ "file_path": "/workspace/.keep", "content": "" }),
            created("/workspace/.keep", ""),
            None,
        ),
    ];
    for (tool, input, output, patch) in cases {
        let harness = started("Change it.").await;
        harness.offer(tool_frame("change", tool, input)).await;
        let result = with(
            tool_result_frame("change", json!("The file has been updated successfully.")),
            json!({ "tool_use_result": output }),
        );
        harness.offer(result).await;
        harness.finish("change-done").await;
        let item = harness.native_item("change");
        assert_eq!(item["type"], "file_change");
        assert_eq!(item.get("diffStr").and_then(Value::as_str), patch);
    }
}

// 12763 "preserves typed Claude plans and todos through generic tool completion"
#[tokio::test(start_paused = true)]
async fn keeps_plans_and_todos_beside_their_tool_calls() {
    let todo = |content: &str, status: &str| json!({ "todos": [{ "content": content, "status": status }] });
    let harness = started("Plan the work.").await;
    let first = tool_frame("tool-todo-1", "TodoWrite", todo("Inspect", "in_progress"));
    harness.offer(first.clone()).await;
    harness.offer(first).await;
    harness
        .offer(tool_result_frame("tool-todo-1", json!("ok")))
        .await;
    let mode = |mode: &str| json!({ "permissionMode": mode });
    harness
        .offer(system_frame("init", "init-1", mode("bypassPermissions")))
        .await;
    harness
        .offer(system_frame("status", "status-1", mode("plan")))
        .await;
    harness
        .offer(system_frame("init", "init-2", mode("plan")))
        .await;
    harness.finish("todo-recorded").await;

    harness
        .start(harness.turn("plan-2", 2, "Finish the plan."))
        .await
        .unwrap();
    let markdown = "# Ready to implement\n\n1. Ship it.";
    let plan = json!({ "plan": markdown });
    harness
        .ask_tool("tool-exit-plan-1", "ExitPlanMode", plan.clone(), json!({}))
        .await;
    let mut both = tool_frame("tool-todo-2", "TodoWrite", todo("Inspect", "completed"));
    both["message"]["content"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "type": "tool_use", "id": "tool-exit-plan-1", "name": "ExitPlanMode", "input": plan,
        }));
    harness.offer(both).await;
    let child = tool_frame(
        "tool-subagent-todo",
        "TodoWrite",
        todo("Child-only work", "in_progress"),
    );
    harness
        .offer(with(
            child,
            json!({ "parent_tool_use_id": "tool-parent-agent" }),
        ))
        .await;
    harness
        .offer(results_frame(
            "both-done",
            json!([
                { "type": "tool_result", "tool_use_id": "tool-todo-2", "content": "ok" },
                { "type": "tool_result", "tool_use_id": "tool-exit-plan-1", "content": "ok" },
            ]),
        ))
        .await;
    harness
        .offer(tool_frame(
            "tool-todo-3",
            "TodoWrite",
            todo("Implement", "pending"),
        ))
        .await;
    harness
        .offer(tool_result_frame("tool-todo-3", json!("ok")))
        .await;
    harness.finish("plan-captured").await;

    let todos = latest(harness.items("todo_list"));
    assert_eq!(todos.len(), 3);
    assert_eq!(todos[1]["status"], "completed");
    assert_eq!(
        field(&todos[1..], "steps"),
        [
            json!([{ "id": "todo-0", "text": "Inspect", "status": "completed" }]),
            json!([{ "id": "todo-0", "text": "Implement", "status": "pending" }]),
        ]
    );
    assert_eq!(todos[1]["runId"], todos[2]["runId"]);
    let proposed = latest(harness.items("proposed_plan"));
    assert_eq!(field(&proposed, "markdown"), [markdown]);
    for call in ["tool-todo-2", "tool-exit-plan-1"] {
        assert_eq!(harness.native_item(call)["nativeItemRef"]["nativeId"], call);
        assert!(
            harness
                .items("dynamic_tool")
                .iter()
                .any(|item| item["nativeItemRef"]["nativeId"] == call)
        );
    }
    let proposed_plans = latest(harness.plans("proposed_plan"));
    assert_eq!(field(&proposed_plans, "status"), ["active"]);
    assert_eq!(
        field(&latest(harness.plans("todo_list")), "status"),
        ["superseded", "superseded", "active"]
    );
    assert_eq!(
        field(&harness.requested("set_permission_mode"), "mode"),
        ["bypassPermissions"]
    );
}

struct TaskCall {
    tool: &'static str,
    input: Value,
    output: Value,
    /// What a subagent's result says instead of the structured output.
    text: String,
}

fn create_task(id: &str, subject: &str) -> TaskCall {
    TaskCall {
        tool: "TaskCreate",
        input: json!({
            "subject": format!("Requested {subject}"),
            "description": format!("Work on {subject}."),
        }),
        output: json!({ "task": { "id": id, "subject": subject } }),
        text: format!("Task #{id} created successfully: {subject}"),
    }
}

fn update_task(input: Value) -> TaskCall {
    let id = input["taskId"].clone();
    TaskCall {
        tool: "TaskUpdate",
        text: format!("Updated task #{} status", id.as_str().unwrap()),
        output: json!({ "success": true, "taskId": id, "updatedFields": ["status"] }),
        input,
    }
}

fn set_status(id: &str, status: &str) -> TaskCall {
    update_task(json!({ "taskId": id, "status": status }))
}

fn list_tasks(tasks: Value) -> TaskCall {
    TaskCall {
        tool: "TaskList",
        input: json!({}),
        output: json!({ "tasks": tasks }),
        text: "Task tool finished.".to_owned(),
    }
}

struct Tasks {
    harness: Harness,
    config: tempfile::TempDir,
    calls: usize,
    turns: u64,
}

impl Tasks {
    async fn new() -> Self {
        Self::with_list_id(None).await
    }

    async fn with_list_id(list_id: Option<&str>) -> Self {
        let config = tempfile::tempdir().unwrap();
        // Read against the turn's folder, as Claude Code does.
        let from_cwd = match config.path().strip_prefix("/") {
            Ok(rest) => Path::new("..").join(rest),
            Err(_) => config.path().to_path_buf(),
        };
        let mut environment = claude_home(&from_cwd);
        if let Some(id) = list_id {
            environment.push(("CLAUDE_CODE_TASK_LIST_ID".to_owned(), id.to_owned()));
        }
        let options = Options {
            environment,
            ..Options::default()
        };
        Self {
            harness: Harness::with(options).await,
            config,
            calls: 0,
            turns: 0,
        }
    }

    /// Claude Code's folder for a task list.
    fn stored(&self, list: &str) -> PathBuf {
        let directory = self.config.path().join("tasks").join(list);
        std::fs::create_dir_all(&directory).unwrap();
        directory
    }

    async fn start(&mut self) {
        self.turns += 1;
        let attempt = format!("tasks-{}", self.turns);
        let turn = self
            .harness
            .turn(&attempt, self.turns, "Update the task list.");
        self.harness.start(turn).await.unwrap();
    }

    async fn finish(&self) {
        let status = self.harness.finish(&format!("done-{}", self.turns)).await;
        assert_eq!(status, "completed");
    }

    async fn call(&mut self, call: TaskCall) {
        self.call_with(call, None, json!({}), json!({})).await;
    }

    async fn call_with(
        &mut self,
        call: TaskCall,
        parent: Option<&str>,
        result: Value,
        more: Value,
    ) {
        self.calls += 1;
        let id = format!("task-call-{}", self.calls);
        let owner = json!({ "parent_tool_use_id": parent });
        self.harness
            .offer(with(tool_frame(&id, call.tool, call.input), owner.clone()))
            .await;
        let text = if parent.is_some() {
            call.text
        } else {
            "Task tool finished.".to_owned()
        };
        let mut frame = with(tool_result_frame(&id, json!(text)), owner);
        merge(&mut frame["message"]["content"][0], result);
        // Subagent results carry only the text.
        if parent.is_none() {
            frame["tool_use_result"] = call.output;
        }
        if let Some(kind) = more.get("nonExecutionKind") {
            frame["tool_result_meta"] = json!([{ "id": id, "non_execution_kind": kind }]);
        }
        if more.get("extraResult").is_some() {
            frame["message"]["content"]
                .as_array_mut()
                .unwrap()
                .push(json!({
                    "type": "tool_result", "tool_use_id": "unrelated-tool", "content": "ok",
                }));
        }
        self.harness.offer(frame).await;
    }

    async fn launch_subagent(&self, tool_use_id: &str) {
        let fields = json!({
            "task_id": format!("task-{tool_use_id}"),
            "tool_use_id": tool_use_id,
            "description": "Work on tasks",
            "task_type": "local_agent",
        });
        self.harness
            .offer(system_frame("task_started", "subagent-started", fields))
            .await;
    }

    fn plans(&self) -> Vec<Value> {
        self.harness.plans("todo_list")
    }

    fn last_steps(&self) -> Value {
        self.plans().pop().unwrap()["steps"].take()
    }
}

fn step(id: &str, text: &str, status: &str) -> Value {
    json!({ "id": format!("task-{id}"), "text": text, "status": status })
}

// "projects TaskCreate and TaskUpdate into one plan per turn and supersedes it later"
#[tokio::test(start_paused = true)]
async fn task_tools_make_one_plan_per_turn() {
    let mut tasks = Tasks::new().await;
    tasks.start().await;
    tasks.call(create_task("1", "Inspect")).await;
    tasks.call(create_task("2", "Implement")).await;
    tasks.call(set_status("1", "in_progress")).await;
    tasks.finish().await;
    let first = tasks.plans();
    assert_eq!(first.len(), 3);
    assert_eq!(latest(first.clone()).len(), 1);
    assert_eq!(
        first[2]["steps"],
        json!([
            step("1", "Inspect", "running"),
            step("2", "Implement", "pending")
        ])
    );

    tasks.start().await;
    let completed = json!({ "taskId": "1", "status": "completed", "subject": "Inspected" });
    tasks.call(update_task(completed)).await;
    tasks.finish().await;
    let later = tasks.plans().split_off(first.len());
    assert_eq!(later.len(), 2);
    assert_eq!(later[0]["id"], first[2]["id"]);
    assert_eq!(later[0]["status"], "superseded");
    assert_ne!(later[1]["id"], first[2]["id"]);
    assert_ne!(later[1]["runId"], first[2]["runId"]);
    assert_eq!(
        later[1]["steps"],
        json!([
            step("1", "Inspected", "completed"),
            step("2", "Implement", "pending")
        ])
    );
}

// "removes deleted tasks without resurrecting them on later updates or turns"
#[tokio::test(start_paused = true)]
async fn deleted_tasks_stay_deleted() {
    let mut tasks = Tasks::new().await;
    tasks.start().await;
    tasks.call(create_task("1", "Discard")).await;
    tasks.call(create_task("2", "Keep")).await;
    tasks.call(set_status("1", "deleted")).await;
    tasks.call(set_status("1", "pending")).await;
    tasks.finish().await;
    assert_eq!(tasks.plans().len(), 3);
    assert_eq!(tasks.last_steps(), json!([step("2", "Keep", "pending")]));

    tasks.start().await;
    tasks.call(set_status("2", "in_progress")).await;
    tasks.finish().await;
    assert_eq!(tasks.last_steps(), json!([step("2", "Keep", "running")]));
    for plan in &tasks.plans()[2..] {
        assert!(!plan["steps"].to_string().contains("task-1"));
    }
}

// "recovers persisted tasks on the first $tool.name after restart" (2 cases)
#[tokio::test(start_paused = true)]
async fn recovers_stored_tasks_after_a_restart() {
    for (call, list_id, directory, status) in [
        (
            set_status("2", "completed"),
            None,
            NATIVE_SESSION,
            "completed",
        ),
        (
            create_task("2", "Implement"),
            Some(" list/ID "),
            "list-ID",
            "pending",
        ),
    ] {
        let mut tasks = Tasks::with_list_id(list_id).await;
        let stored = tasks.stored(directory);
        // The tool has already written its result before the CLI prints the frame.
        for task in [
            json!({ "id": "1", "subject": "Inspect", "status": "completed" }),
            json!({ "id": "2", "subject": "Implement", "status": status }),
            json!({
                "id": "3", "subject": "Internal", "status": "pending",
                "metadata": { "_internal": true },
            }),
        ] {
            let file = stored.join(format!("{}.json", task["id"].as_str().unwrap()));
            let task = with(
                task,
                json!({ "description": "", "blocks": [], "blockedBy": [] }),
            );
            std::fs::write(file, task.to_string()).unwrap();
        }
        std::fs::write(stored.join("4.json"), "{").unwrap();
        std::fs::create_dir(stored.join("5.json")).unwrap();
        tasks.start().await;
        tasks.call(call).await;
        tasks.finish().await;
        assert_eq!(
            field(&tasks.plans(), "steps"),
            [json!([
                step("1", "Inspect", "completed"),
                step("2", "Implement", status)
            ])]
        );
    }
}

// "publishes an empty task list when the first TaskUpdate after restart deletes the last task"
#[tokio::test(start_paused = true)]
async fn shows_an_empty_list_when_the_last_task_is_deleted() {
    let mut tasks = Tasks::new().await;
    // Claude has removed the task's file before it prints the frame.
    std::fs::write(tasks.stored(NATIVE_SESSION).join(".highwatermark"), "1").unwrap();
    tasks.start().await;
    tasks.call(set_status("1", "deleted")).await;
    tasks.finish().await;
    assert_eq!(field(&tasks.plans(), "steps"), [json!([])]);
}

// "replaces task state with TaskList, including an empty list"
#[tokio::test(start_paused = true)]
async fn a_task_list_replaces_the_known_tasks() {
    let mut tasks = Tasks::new().await;
    tasks.start().await;
    tasks.call(create_task("1", "Stale")).await;
    let listed = json!([
        { "id": "2", "subject": "Queued", "status": "pending", "blockedBy": [] },
        { "id": "3", "subject": "Working", "status": "in_progress", "blockedBy": [] },
        { "id": "4", "subject": "Done", "status": "completed", "blockedBy": [] },
    ]);
    tasks.call(list_tasks(listed)).await;
    tasks.call(set_status("1", "in_progress")).await;
    tasks.call(set_status("2", "in_progress")).await;
    tasks.call(list_tasks(json!([]))).await;
    tasks.call(set_status("2", "pending")).await;
    tasks.finish().await;
    let rest = [
        step("3", "Working", "running"),
        step("4", "Done", "completed"),
    ];
    let plans = tasks.plans();
    assert_eq!(plans.len(), 4);
    assert_eq!(
        field(&plans[1..], "steps"),
        [
            json!([step("2", "Queued", "pending"), rest[0], rest[1]]),
            json!([step("2", "Queued", "running"), rest[0], rest[1]]),
            json!([]),
        ]
    );
}

// "applies subagent task tools to the parent turn's shared task list"
#[tokio::test(start_paused = true)]
async fn subagents_share_the_turns_task_list() {
    const PARENT: Option<&str> = Some("tool-parent-agent");
    let mut tasks = Tasks::new().await;
    tasks.start().await;
    tasks.call(create_task("1", "Main task")).await;
    tasks.launch_subagent("tool-parent-agent").await;
    let refused = TaskCall {
        text: "Tests must pass before completing.".to_owned(),
        ..set_status("2", "completed")
    };
    for (call, result, more) in [
        (set_status("1", "completed"), json!({}), json!({})),
        (create_task("2", "Child task"), json!({}), json!({})),
        (refused, json!({}), json!({})),
        (
            set_status("2", "in_progress"),
            json!({ "is_error": true }),
            json!({}),
        ),
        // A cancelled call never ran, even without `is_error`.
        (
            set_status("2", "completed"),
            json!({}),
            json!({ "nonExecutionKind": "cancelled" }),
        ),
    ] {
        tasks.call_with(call, PARENT, result, more).await;
    }
    tasks.finish().await;
    let plans = tasks.plans();
    assert_eq!(plans.len(), 3);
    assert_eq!(latest(plans).len(), 1);
    assert_eq!(
        tasks.last_steps(),
        json!([
            step("1", "Main task", "completed"),
            step("2", "Child task", "pending")
        ])
    );
}

// "recovers persisted tasks when a subagent's TaskList comes first"
#[tokio::test(start_paused = true)]
async fn recovers_stored_tasks_from_a_subagents_list() {
    let mut tasks = Tasks::new().await;
    let task = json!({ "id": "1", "subject": "Inspect", "status": "pending", "blockedBy": [] });
    let file = tasks.stored(NATIVE_SESSION).join("1.json");
    std::fs::write(file, task.to_string()).unwrap();
    tasks.start().await;
    tasks.launch_subagent("tool-parent-agent").await;
    let listed = list_tasks(json!([]));
    tasks
        .call_with(listed, Some("tool-parent-agent"), json!({}), json!({}))
        .await;
    tasks.call(set_status("1", "completed")).await;
    tasks.finish().await;
    assert_eq!(
        tasks.last_steps(),
        json!([step("1", "Inspect", "completed")])
    );
}

// "does not associate structured task output with multiple tool results"
#[tokio::test(start_paused = true)]
async fn structured_output_belongs_to_a_single_result() {
    let mut tasks = Tasks::new().await;
    tasks.start().await;
    tasks
        .call_with(
            create_task("1", "Ambiguous"),
            None,
            json!({}),
            json!({ "extraResult": true }),
        )
        .await;
    tasks.finish().await;
    assert_eq!(tasks.plans(), Vec::<Value>::new());
}

fn wake_task(subtype: &str, uuid: &str, fields: Value) -> Value {
    let task = json!({ "task_id": "wake-task", "tool_use_id": "toolu_wake" });
    system_frame(subtype, uuid, with(task, fields))
}

// 16487 "keeps a queued wake turn's tool callback with its continuation in %s mode" (2 cases)
#[tokio::test(start_paused = true)]
async fn a_queued_wakes_plan_belongs_to_its_continuation() {
    const PLAN: &str = "toolu_01WakePlanExitPlanMode";
    for mode in ["full-access", "approval-required"] {
        let harness = Harness::new().await;
        let turn = |attempt: &str, ordinal: u64, text: &str| {
            with_policy(harness.turn(attempt, ordinal, text), mode)
        };
        harness
            .start(turn("wake-1", 1, "Run the build in the background."))
            .await
            .unwrap();
        let background = wake_task(
            "task_started",
            "wake-started",
            json!({
                "description": "Run the build",
                "is_backgrounded": true,
                "task_type": "local_bash",
            }),
        );
        harness.offer(stamped(&harness, background, 0)).await;
        harness
            .offer(stamped(&harness, result_frame("started", "STARTED"), 0))
            .await;
        assert_eq!(harness.terminals().len(), 1);

        harness
            .start(turn("wake-2", 2, "Reply with exactly: USER_REPLY"))
            .await
            .unwrap();
        let notification = wake_task(
            "task_notification",
            "wake-notified",
            json!({
                "status": "completed",
                "output_file": "/tmp/tasks/wake-task.output",
                "summary": "Run the build",
            }),
        );
        harness.offer(notification).await;
        // The CLI asks for permission only after it printed the call.
        let markdown = "# Wake plan\n\n1. Report the background result.";
        let plan = json!({ "plan": markdown });
        harness
            .offer(tool_frame(PLAN, "ExitPlanMode", plan.clone()))
            .await;
        harness
            .ask_tool(PLAN, "ExitPlanMode", plan, json!({}))
            .await;
        let answer = harness.answer_to(PLAN).unwrap();
        assert_eq!(answer["behavior"], "deny");
        assert!(
            answer["message"]
                .as_str()
                .unwrap()
                .contains("The client captured your proposed plan")
        );
        harness
            .offer(results_frame(
                "plan-captured",
                json!([{
                    "type": "tool_result",
                    "tool_use_id": PLAN,
                    "content": "The client captured your proposed plan.",
                    "is_error": true,
                }]),
            ))
            .await;
        let wake_result = with(
            result_frame("wake-result", "The build passed."),
            json!({ "origin": { "kind": "task-notification" } }),
        );
        harness.offer(wake_result).await;
        assert_eq!(harness.terminals().len(), 1);

        harness
            .offer(stamped(
                &harness,
                assistant_frame("user-reply", "USER_REPLY"),
                1,
            ))
            .await;
        harness
            .offer(stamped(
                &harness,
                result_frame("user-done", "USER_REPLY"),
                1,
            ))
            .await;
        assert_eq!(harness.terminals().len(), 2);

        let continuation = with(
            turn("wake-3", 3, "Background task completed."),
            json!({ "message": { "createdBy": "agent", "creationSource": "provider" } }),
        );
        harness.start(continuation).await.unwrap();
        harness.settle().await;
        assert_eq!(harness.terminals().len(), 3);

        let run = "run-wake-3";
        let calls = harness.items("dynamic_tool");
        assert!(!calls.is_empty());
        assert!(calls.iter().all(|item| item["runId"] == run));
        let proposed = latest(harness.items("proposed_plan"));
        assert_eq!(field(&proposed, "runId"), [run]);
        let plans = harness.plans("proposed_plan");
        assert!(!plans.is_empty());
        assert!(plans.iter().all(|plan| plan["runId"] == run));
        let mut items: Vec<Value> = harness
            .events_of("turn_item.updated")
            .iter()
            .map(|event| event["turnItem"].clone())
            .collect();
        items = latest(items);
        items.retain(|item| item["runId"] == "run-wake-2");
        assert_eq!(field(&items, "type"), ["assistant_message"]);
    }
}

// 16930 "answers an approval a held wake turn raises without waiting for the echo"
#[tokio::test(start_paused = true)]
async fn an_approval_of_held_output_does_not_wait_for_the_echo() {
    let harness = Harness::new().await;
    let turn = |attempt: &str, ordinal: u64, text: &str| {
        with_policy(harness.turn(attempt, ordinal, text), "approval-required")
    };
    harness.start(turn("held-1", 1, "First.")).await.unwrap();
    harness
        .offer(stamped(&harness, assistant_frame("one", "One."), 0))
        .await;
    harness
        .offer(stamped(&harness, result_frame("one-done", "One."), 0))
        .await;
    harness.start(turn("held-2", 2, "Second.")).await.unwrap();
    let input = json!({ "command": "git status" });
    harness
        .offer(tool_frame("wake-bash", "Bash", input.clone()))
        .await;
    harness
        .ask_tool("wake-bash", "Bash", input, json!({}))
        .await;
    let card = harness.open_card();
    assert_eq!(harness.native_item("wake-bash")["runId"], "run-held-2");
    harness
        .respond(&card, json!({ "decision": "accept" }))
        .await
        .unwrap();
    let answer = harness.answer_to("wake-bash").unwrap();
    assert_eq!(answer["behavior"], "allow");
}

// 17049 "closes $card card when Claude withdraws its request" (2 cases)
#[tokio::test(start_paused = true)]
async fn a_withdrawn_request_closes_its_card() {
    let question = json!({ "questions": [{
        "header": "Target",
        "question": "Where should this deploy?",
        "options": [
            { "label": "Production", "description": "Deploy to production." },
            { "label": "Staging", "description": "Deploy to staging." },
        ],
        "multiSelect": false,
    }] });
    for (tool, input) in [
        ("Bash", json!({ "command": "echo probe" })),
        ("AskUserQuestion", question),
    ] {
        let harness = Harness::new().await;
        let turn = harness.turn("withdrawn", 1, "Run the probe.");
        harness
            .start(with_policy(turn, "approval-required"))
            .await
            .unwrap();
        harness.ask_tool("withdrawn", tool, input, json!({})).await;
        let card = harness.open_card();
        harness.withdraw("withdrawn").await;
        harness
            .offer(stamped(&harness, result_frame("done", "Done."), 0))
            .await;
        let events = harness.events();
        let end = events
            .iter()
            .position(|event| event["type"] == "turn.terminal")
            .unwrap();
        // The cancellation lands before the turn's end finalizes the run.
        for (kind, name, key, id) in [
            (
                "runtime_request.updated",
                "runtimeRequest",
                "id",
                &card["id"],
            ),
            ("node.updated", "node", "id", &card["nodeId"]),
            ("turn_item.updated", "turnItem", "nodeId", &card["nodeId"]),
        ] {
            let last = events[..end]
                .iter()
                .rfind(|event| event["type"] == kind && event[name][key] == *id)
                .unwrap();
            assert_eq!(last[name]["status"], "cancelled", "{kind}");
        }
    }
}

// 17142 "releases output held for a prompt echo when the stream ends"
#[tokio::test(start_paused = true)]
async fn held_output_is_shown_when_the_stream_ends() {
    let harness = started("First.").await;
    harness
        .offer(stamped(&harness, assistant_frame("one", "One."), 0))
        .await;
    harness
        .offer(stamped(&harness, result_frame("one-done", "One."), 0))
        .await;
    harness
        .start(harness.turn("echo-2", 2, "Second."))
        .await
        .unwrap();
    harness.offer(assistant_frame("two", "Two.")).await;
    assert_eq!(assistant_texts(&harness), ["One."]);
    harness.offer(Value::Null).await;
    assert_eq!(assistant_texts(&harness), ["One.", "Two."]);
    assert_eq!(
        field(&harness.terminals(), "status"),
        ["completed", "failed"]
    );
}

fn focused_pane(focus: Value) -> Value {
    system_frame(
        "ui_panes",
        "pane",
        json!({
            "panes": [{
                "id": "blast-radius",
                "title": "Blast Radius",
                "plugin": "blast-radius",
                "rows": 10,
            }],
            "shown_id": "blast-radius",
            "focused_id": null,
            "focus_requested_id": focus,
        }),
    )
}

// 17456 "fails a turn whose mod requests focus for a pane T3 cannot show" and "keeps a turn
// running beside a passive mod pane"
#[tokio::test(start_paused = true)]
async fn a_mod_that_waits_in_its_pane_fails_the_turn() {
    for focus in [true, false] {
        let harness = started("Run rm -r build").await;
        let requested = if focus {
            json!("blast-radius")
        } else {
            Value::Null
        };
        harness.offer(focused_pane(requested)).await;
        harness
            .offer(system_frame(
                "ui_invalidate",
                "pane-invalidated",
                json!({ "event": "ui.render" }),
            ))
            .await;
        let notice = json!({ "content": "Processing barrier.", "level": "warning" });
        harness
            .offer(system_frame("informational", "barrier", notice))
            .await;
        if !focus {
            assert_eq!(harness.terminals(), Vec::<Value>::new());
            assert_eq!(harness.items("system_notice").len(), 1);
            continue;
        }
        let terminal = harness.terminals().pop().unwrap();
        assert_eq!(terminal["status"], "failed");
        assert_eq!(terminal["failure"]["code"], "claude_mod_ui_unsupported");
        assert!(
            terminal["failure"]["message"]
                .as_str()
                .unwrap()
                .contains("blast-radius")
        );
        // The held tool call is abandoned with the process, never answered.
        assert_eq!(harness.requested("interrupt"), Vec::<Value>::new());
        assert!(
            super::lock(&harness.seen)
                .stdout
                .last()
                .unwrap()
                .send(json!({}))
                .is_err()
        );
    }
}

// "runs a follow-up in a fresh query while the mod-blocked query is closing"
#[tokio::test(start_paused = true)]
async fn a_follow_up_waits_for_the_blocked_process_to_end() {
    let options = Options {
        close_delay: Duration::from_secs(1),
        ..Options::default()
    };
    let harness = start_with(options, "Run rm -r build").await;
    harness.offer(focused_pane(json!("blast-radius"))).await;
    assert_eq!(field(&harness.terminals(), "status"), ["failed"]);
    harness
        .start(harness.turn("after-pane", 2, "Go on."))
        .await
        .unwrap();
    assert_eq!(harness.processes(), 2);
    assert_eq!(harness.offered().len(), 2);
    assert_eq!(harness.finish("after-pane-result").await, "completed");
}

fn synthetic(uuid: &str, text: &str) -> Value {
    let message = json!({ "model": "<synthetic>", "id": uuid, "stop_reason": "end_turn" });
    with(assistant_frame(uuid, text), json!({ "message": message }))
}

fn goals(harness: &Harness) -> Vec<Value> {
    harness
        .events_of("provider_thread.updated")
        .iter()
        .filter_map(|event| event["providerThread"].get("goal"))
        .filter(|goal| !goal.is_null())
        .cloned()
        .collect()
}

async fn goal_turn(goal: Value, text: &str) -> Harness {
    let harness = Harness::new().await;
    let turn = with(
        harness.turn("goal", 1, text),
        json!({ "providerThread": { "goal": goal } }),
    );
    harness.start(turn).await.unwrap();
    harness
}

// 26378 "tracks a /goal through unmet checks until Claude stops on its own"
#[tokio::test(start_paused = true)]
async fn tracks_a_goal_until_claude_stops_on_its_own() {
    let condition = "all tests pass";
    let harness = started(&format!("/goal {condition}")).await;
    let unmet = with(
        results_frame(
            "goal-check-1",
            json!([{
                "type": "text",
                "text": format!("Stop hook feedback:\n[{condition}]: One test still fails."),
            }]),
        ),
        json!({ "isSynthetic": true }),
    );
    for frame in [
        synthetic("goal-set", &format!("Goal set: {condition}")),
        assistant_frame("goal-work-1", "Fixing the first test."),
        unmet,
        assistant_frame("goal-work-2", "All tests pass now."),
    ] {
        harness.offer(frame).await;
    }
    assert_eq!(harness.finish("goal-result").await, "completed");
    assert_eq!(
        goals(&harness),
        [
            json!({ "objective": condition, "status": "active", "checks": 0 }),
            json!({
                "objective": condition,
                "status": "active",
                "checks": 1,
                "lastCheck": "One test still fails.",
            }),
            json!({ "objective": condition, "status": "complete", "checks": 1 }),
        ]
    );
}

// "keeps a goal active after a command turn with no model output"
#[tokio::test(start_paused = true)]
async fn a_command_turn_does_not_complete_the_goal() {
    let goal = json!({ "objective": "the build is green", "status": "active", "checks": 2 });
    let harness = goal_turn(goal.clone(), "/goal").await;
    harness
        .offer(synthetic(
            "goal-show",
            "Goal active: the build is green (2 turns)",
        ))
        .await;
    let shown = with(
        result_frame("goal-show-result", ""),
        json!({ "num_turns": 0 }),
    );
    harness.offer(shown).await;
    assert_eq!(harness.terminals().len(), 1);
    assert_eq!(goals(&harness).pop(), Some(goal));
}

// "keeps the CLI's goal confirmation out of the conversation"
#[tokio::test(start_paused = true)]
async fn a_goals_confirmation_is_not_shown() {
    let goal = json!({ "objective": "all tests pass", "status": "active", "checks": 1 });
    let harness = goal_turn(goal, "/goal clear").await;
    harness
        .offer(synthetic("goal-clear", "Goal cleared: all tests pass"))
        .await;
    let cleared = with(
        result_frame("goal-clear-result", "Goal cleared: all tests pass\n"),
        json!({ "num_turns": 0 }),
    );
    harness.offer(cleared).await;
    assert_eq!(harness.terminals().len(), 1);
    assert!(
        harness
            .events_of("provider_thread.updated")
            .iter()
            .any(|event| event["providerThread"].get("goal") == Some(&Value::Null))
    );
    assert_eq!(assistant_texts(&harness), Vec::<Value>::new());
}

// "drops a goal the CLI clears after an unrecoverable error"
#[tokio::test(start_paused = true)]
async fn drops_a_goal_cleared_after_an_unrecoverable_error() {
    let goal = json!({ "objective": "all tests pass", "status": "active", "checks": 1 });
    let harness = goal_turn(goal, "Continue.").await;
    let refused = with(
        assistant_frame("goal-api-error", "Prompt is too long"),
        json!({ "error": "invalid_request" }),
    );
    harness.offer(refused).await;
    let notice = json!({
        "content": "Goal cleared after an unrecoverable error (context limit reached): \"all tests pass\". Run /goal again to continue.",
        "level": "warning",
    });
    harness
        .offer(system_frame("informational", "goal-notice", notice))
        .await;
    let failed = with(
        result_frame("goal-error-result", "Prompt is too long"),
        json!({ "is_error": true, "terminal_reason": "prompt_too_long" }),
    );
    harness.offer(failed).await;
    assert_eq!(field(&harness.terminals(), "status"), ["failed"]);
    assert_eq!(harness.latest_thread()["goal"], Value::Null);
}

// 26499 "defers goal completion until an ambient subagent finishes and Claude checks again"
#[tokio::test(start_paused = true)]
async fn a_running_subagent_defers_the_goals_completion() {
    let condition = "the review finds no bugs";
    let (task, launch) = ("task-goal-review", "toolu-goal-review");
    let harness = started(&format!("/goal {condition}")).await;
    let ambient = json!({ "ambient": true, "skip_transcript": true });
    for frame in [
        synthetic("goal-set", &format!("Goal set: {condition}")),
        with(super::wake_tests::subagent_started(task, launch), ambient),
        assistant_frame("goal-wait", "Waiting for the review."),
    ] {
        harness.offer(frame).await;
    }
    assert_eq!(harness.finish("goal-result").await, "completed");
    let goal = |status: &str| json!({ "objective": condition, "status": status, "checks": 0 });
    assert_eq!(goals(&harness).pop(), Some(goal("active")));
    harness
        .offer(super::wake_tests::ended(task, launch, "No bugs found."))
        .await;
    harness
        .offer(super::background_tests::init("wake-init"))
        .await;
    assert_eq!(harness.continuations().len(), 1);
    assert_eq!(goals(&harness).pop().unwrap()["status"], "active");
    harness.continue_turn("goal-wake", 2).await;
    harness
        .offer(assistant_frame("goal-wake-work", "No bugs found."))
        .await;
    let result = result_frame("goal-wake-result", "No bugs found.");
    harness
        .offer(super::background_tests::notified(result))
        .await;
    assert_eq!(
        field(&harness.terminals(), "status"),
        ["completed", "completed"]
    );
    assert_eq!(goals(&harness).pop(), Some(goal("complete")));
}

// 26593 "leaves the goal $status with a running $taskType task"
#[tokio::test(start_paused = true)]
async fn only_model_work_keeps_a_goal_active() {
    for (task_type, status) in [(Some("mcp_task"), "complete"), (None, "active")] {
        let harness = started("/goal the docs build").await;
        let mut task = json!({ "task_id": "task-goal-docs", "description": "Watch the docs" });
        if let Some(task_type) = task_type {
            task["task_type"] = json!(task_type);
        }
        for frame in [
            synthetic("goal-set", "Goal set: the docs build"),
            system_frame("task_started", "goal-start", task),
            assistant_frame("goal-work", "The docs build."),
        ] {
            harness.offer(frame).await;
        }
        assert_eq!(harness.finish("goal-result").await, "completed");
        assert_eq!(goals(&harness).pop().unwrap()["status"], status);
    }
}
