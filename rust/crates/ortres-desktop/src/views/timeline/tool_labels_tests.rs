use serde_json::json;

use super::*;

fn tool(item: Value) -> Tool {
    read(&Row::from(item), Some("C:\\repo"), &I18n::default()).unwrap()
}

#[test]
fn names_each_call_as_the_web_app_does() {
    for (item, label, icon) in [
        (
            json!({"type": "command_execution", "title": null, "input": "ls -la"}),
            "ls -la",
            Icon::Terminal,
        ),
        (
            json!({"type": "command_execution", "input": "", "status": "failed"}),
            "Failed command",
            Icon::Terminal,
        ),
        (
            json!({"type": "file_change", "fileName": "C:\\repo\\src\\a.rs"}),
            "repo/src/a.rs",
            Icon::Edit,
        ),
        (
            json!({"type": "file_change", "fileName": "a.rs",
                "changes": [{"path": "a.rs"}, {"path": "b.rs"}, {"path": "c.rs"}]}),
            "repo/a.rs +2 more",
            Icon::Edit,
        ),
        (
            json!({"type": "file_search", "pattern": "fn main"}),
            "Searched fn main",
            Icon::Search,
        ),
        (
            json!({"type": "web_search", "patterns": ["egui", "rust"]}),
            "egui, rust",
            Icon::Globe,
        ),
        (
            json!({"type": "dynamic_tool", "toolName": "Read", "input": {"file_path": "/etc/hosts"}}),
            "Read /etc/hosts",
            Icon::Eye,
        ),
        (
            json!({"type": "dynamic_tool", "toolName": "Grep", "input": {"pattern": "x", "path": "src"}}),
            "Searched x in src",
            Icon::Search,
        ),
        (
            json!({"type": "dynamic_tool", "toolName": "mcp__linear__get_issue", "input": {}}),
            "Mcp__linear__get_issue",
            Icon::Wrench,
        ),
        (
            json!({"type": "dynamic_tool", "toolName": "x", "title": "look up completed"}),
            "Look up",
            Icon::Wrench,
        ),
        (
            json!({"type": "dynamic_tool", "toolName": "js", "input": {"code": "1"}}),
            "Run JavaScript",
            Icon::Code,
        ),
        (
            json!({"type": "reasoning", "text": "**Plan**\n\nLook  at it"}),
            "Plan Look at it",
            Icon::Brain,
        ),
        (
            json!({"type": "approval_request", "requestKind": "command", "prompt": "rm a"}),
            "rm a",
            Icon::Message,
        ),
        (
            json!({"type": "notification", "summary": "Build done", "outcome": "completed",
                "source": {"kind": "command"}}),
            "Build done",
            Icon::Terminal,
        ),
    ] {
        let tool = tool(item);
        assert_eq!((&*tool.label, tool.icon), (label, icon));
    }
}

fn now(item: Value, present: bool) -> String {
    let shown = tool(item.clone());
    live(&Row::from(item), &shown, None, present, &I18n::default())
}

#[test]
fn a_call_on_its_own_or_running_has_other_words() {
    let edit = tool(json!({"type": "file_change", "fileName": "a.rs"}));
    assert_eq!(edit.alone, "Changed 1 file");
    let search = tool(json!({"type": "web_search", "patterns": ["egui"]}));
    assert_eq!(search.alone, "Web search");
    for (status, live) in [
        ("running", "Running cargo"),
        ("completed", "Ran cargo"),
        ("failed", "Failed cargo"),
        ("cancelled", "Stopped cargo"),
    ] {
        let command = json!({"type": "command_execution", "input": "cargo test", "status": status});
        assert_eq!(now(command, false), live);
    }
    let command = |status: &str| json!({"type": "command_execution", "input": "cargo test", "status": status});
    assert_eq!(now(command("completed"), true), "Running cargo");
    assert_eq!(now(command("failed"), true), "Failed cargo");
    let click = json!({"type": "dynamic_tool", "toolName": "preview_click", "status": "completed"});
    assert_eq!(now(click, true), "Clicking in the preview browser");
}

#[test]
fn names_the_tools_of_ortres_by_what_they_did() {
    let own = |name: &str, status: &str, input: Value, output: Value| {
        tool(
            json!({"type": "dynamic_tool", "toolName": format!("mcp__t3-code__{name}"),
            "status": status, "input": input, "output": output}),
        )
    };
    let linked = own(
        "link_pull_request",
        "completed",
        json!({"number": 12}),
        Value::Null,
    );
    assert_eq!(linked.label, "Linked PR #12");
    assert_eq!(
        (linked.icon, linked.action),
        (Icon::PullRequest, Action::Other)
    );
    let linking = own("link_pull_request", "running", json!({}), Value::Null);
    assert_eq!(linking.label, "Linking a pull request");
    let failed = own(
        "link_pull_request",
        "completed",
        json!({}),
        json!({"isError": true, "content": []}),
    );
    assert!(failed.failed);
    assert_eq!(failed.label, "Failed to link a pull request");
    let snapshot = own("preview_snapshot", "completed", json!({}), Value::Null);
    assert_eq!(
        (snapshot.icon, snapshot.action),
        (Icon::Browser, Action::Browser)
    );
}

#[test]
fn an_exit_code_outranks_the_output() {
    let command = |code: Value| {
        tool(
            json!({"type": "command_execution", "input": "x", "exitCode": code,
            "output": "bash: foo: command not found"}),
        )
    };
    assert!(command(Value::Null).failed);
    assert!(!command(json!(0)).failed);
    assert!(command(json!(2)).failed);
}

#[test]
fn an_answered_question_shows_its_answer() {
    let asked = tool(json!({"type": "user_input_request", "questionAnswer": {
        "requestId": "q", "questionTextById": {"a": "Which color?"},
        "answers": {"a": "Đỏ"}, "attachmentsByQuestionId": {}}}));
    assert_eq!(asked.label, "Which color?");
    assert_eq!(asked.detail.as_deref(), Some("Đỏ"));
    assert!(!asked.groups);
    let open = tool(json!({"type": "user_input_request"}));
    assert_eq!((&*open.label, open.groups), ("Input requested", true));
}

#[test]
fn shows_paths_from_the_workspace() {
    for (path, workspace, shown) in [
        ("/w/app/src/a.rs", Some("/w/app/"), "app/src/a.rs"),
        ("/w/app", Some("/w/app"), "app"),
        ("/w/other/a.rs", Some("/w/app"), "/w/other/a.rs"),
        ("./src/a.rs", Some("/w/app"), "app/src/a.rs"),
        ("app/src/a.rs", Some("/w/app"), "app/src/a.rs"),
        ("c:\\Repo\\a.rs", Some("C:\\repo"), "repo/a.rs"),
        ("src\\a.rs", None, "src/a.rs"),
    ] {
        assert_eq!(shown_path(path, workspace), shown, "{path}");
    }
}

#[test]
fn a_pull_request_is_named_by_its_url() {
    let linked = |input: Value| {
        let item = json!({"type": "dynamic_tool", "toolName": "link_pull_request",
            "status": "completed", "input": input});
        tool(item).label
    };
    let url = "https://gitlab.com/a/b/-/merge_requests/7";
    assert_eq!(linked(json!({"url": url, "number": 3})), "Linked MR #7");
    assert_eq!(
        linked(json!({"url": "nothing", "number": 3})),
        "Linked PR #3"
    );
    assert_eq!(linked(json!({"url": "nothing"})), "Linked a pull request");
}

#[test]
fn a_command_that_ended_badly_still_ran() {
    let command = tool(json!({"type": "command_execution", "status": "completed", "exitCode": 1}));
    assert_eq!((&*command.label, command.failed), ("Ran command", true));
}

#[test]
fn a_tool_of_the_browser_or_the_computer_shows_so() {
    let source = |kind: &str| json!({"key": "k", "name": "K", "kind": kind});
    let call = |more: Value| {
        let mut item = json!({"type": "dynamic_tool", "toolName": "x"});
        for (key, value) in more.as_object().unwrap() {
            item[key] = value.clone();
        }
        tool(item)
    };
    let browser = call(json!({"toolSource": source("browser")}));
    assert_eq!(
        (browser.icon, browser.surface),
        (Icon::Browser, Some(Icon::Browser))
    );
    // The source of a computer call can be the program that runs it.
    let computer = call(json!({"toolSurface": "computer", "toolSource": source("integration")}));
    assert_eq!(computer.icon, Icon::Computer);
    assert_eq!(computer.source.unwrap().name, "Computer Use");
}

#[test]
fn only_an_image_counts_as_viewed() {
    for (path, icon) in [
        ("/a/B.PNG", Icon::Eye),
        ("/a/b.txt", Icon::Wrench),
        ("/a\nb.png", Icon::Wrench),
    ] {
        let item = json!({"type": "dynamic_tool", "toolName": "x", "viewedImagePath": path});
        assert_eq!(tool(item).icon, icon, "{path}");
    }
}

#[test]
fn a_computer_call_is_known_by_its_code() {
    let call = |code: &str| {
        tool(
            json!({"type": "dynamic_tool", "toolName": "node_repl.js", "title": "js",
            "status": "failed", "input": {"title": "Restrict it", "code": code},
            "toolSource": {"key": "mcp:node_repl", "name": "node repl", "kind": "integration"}}),
        )
    };
    let typed = call("await sky.type_text({app:'x',text:'y'});");
    assert_eq!(
        (&*typed.label, typed.surface),
        ("Restrict it", Some(Icon::Computer))
    );
    assert_eq!(typed.source.unwrap().key, "computer-use");
    let fetched = call("await fetch('http://127.0.0.1/json/list');");
    assert_eq!(fetched.surface, None);
    assert_eq!(fetched.source.unwrap().key, "mcp:node_repl");
}
