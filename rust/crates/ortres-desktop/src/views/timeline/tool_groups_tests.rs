use ortres_client::store::Row;
use serde_json::{Value, json};

use super::super::tool_labels;
use super::*;

fn said(items: Vec<Value>) -> String {
    let i18n = I18n::default();
    let tools: Vec<Tool> = items
        .into_iter()
        .map(|item| tool_labels::read(&Row::from(item), None, &i18n).unwrap())
        .collect();
    summary(&tools.iter().collect::<Vec<_>>(), &i18n)
}

fn command() -> Value {
    json!({"type": "command_execution", "input": "ls"})
}

fn call(name: &str) -> Value {
    json!({"type": "dynamic_tool", "toolName": name})
}

fn edit(file: &str) -> Value {
    json!({"type": "file_change", "fileName": file})
}

#[test]
fn counts_what_was_done() {
    assert_eq!(said(vec![command(), command()]), "Ran 2 commands");
    assert_eq!(
        said(vec![edit("a"), edit("b"), edit("a")]),
        "Changed 2 files"
    );
    assert_eq!(
        said(vec![call("Read"), command()]),
        "Read 1 file and ran 1 command"
    );
    let thought = || json!({"type": "reasoning", "text": "hm"});
    assert_eq!(said(vec![thought(), command(), thought()]), "Ran 1 command");
    assert_eq!(said(vec![thought(), thought()]), "Thought (×2)");
}

#[test]
fn names_the_two_actions_that_matter_and_counts_the_rest() {
    let items = vec![
        call("Read"),
        call("Grep"),
        call("Task"),
        command(),
        edit("a"),
    ];
    assert_eq!(
        said(items),
        "Ran 1 command, changed 1 file, and performed 3 other actions"
    );
}

#[test]
fn names_the_apps_that_tools_worked_with() {
    let with = |key: &str, kind: &str| {
        let mut item = call("x");
        item["toolSource"] = json!({"key": key, "name": key, "kind": kind});
        item
    };
    assert_eq!(
        said(vec![with("Linear", "integration"), command()]),
        "Used Linear integration and ran 1 command"
    );
    assert_eq!(
        said(vec![
            with("Linear", "integration"),
            with("Slack", "integration")
        ]),
        "Used Linear and Slack integrations"
    );
    assert_eq!(
        said(vec![
            with("Linear", "integration"),
            with("Chrome", "browser")
        ]),
        "Used Linear and Chrome"
    );
}

#[test]
fn checks_of_pull_requests_have_a_form_for_one() {
    let check = || {
        let mut item = call("mcp__t3-code__list_thread_pull_requests");
        item["status"] = "completed".into();
        item
    };
    assert_eq!(said(vec![check()]), "Checked linked pull requests");
    assert_eq!(
        said(vec![check(), check()]),
        "Checked linked pull requests 2 times"
    );
}

fn icon_of(items: Vec<Value>) -> Icon {
    let i18n = I18n::default();
    let items = items.into_iter().map(Row::from);
    let tools: Vec<Tool> = items
        .map(|item| tool_labels::read(&item, None, &i18n).unwrap())
        .collect();
    icon(&tools.iter().collect::<Vec<_>>())
}

#[test]
fn calls_to_own_tools_count_by_what_they_did() {
    let send = |thread: &str| {
        let mut item = call("mcp__t3-code__t3_thread_send");
        item["status"] = "completed".into();
        item["input"] = json!({"threadId": thread});
        item
    };
    assert_eq!(
        said(vec![send("a"), send("b")]),
        "Sent messages to 2 threads"
    );
    // Sending matters more than reading.
    assert_eq!(
        said(vec![call("Read"), send("a"), command()]),
        "Sent 1 message to 1 thread, ran 1 command, and performed 1 other action"
    );
    let made = || json!({"type": "thread_created", "status": "completed", "title": "x"});
    assert_eq!(said(vec![made(), made()]), "Created 2 threads");
}

#[test]
fn a_group_shows_the_icon_of_its_kind() {
    let own = |name: &str| call(&format!("mcp__t3-code__{name}"));
    let surface = |surface: &str| {
        let mut item = call("x");
        item["toolSurface"] = surface.into();
        item
    };
    let asked = || json!({"type": "approval_request", "prompt": "x"});
    let thought = || json!({"type": "reasoning", "text": "hm"});
    for (items, wanted) in [
        (vec![command(), command()], Icon::Terminal),
        (vec![command(), thought()], Icon::Terminal),
        (vec![edit("a"), command()], Icon::Hammer),
        (vec![edit("a")], Icon::Edit),
        (vec![call("Read")], Icon::Eye),
        (vec![call("Grep")], Icon::Search),
        (
            vec![json!({"type": "web_search", "patterns": ["x"]})],
            Icon::Globe,
        ),
        (
            vec![own("link_pull_request"), own("list_thread_pull_requests")],
            Icon::PullRequest,
        ),
        (
            vec![own("preview_click"), own("preview_press")],
            Icon::Browser,
        ),
        (vec![own("device_list")], Icon::Device),
        (vec![own("t3_thread_send")], Icon::Hammer),
        (
            vec![json!({"type": "thread_created", "title": "x"})],
            Icon::Ortres,
        ),
        (vec![call("x"), call("y")], Icon::Hammer),
        (vec![asked(), asked()], Icon::Zap),
        (vec![asked(), call("x")], Icon::Hammer),
        (vec![thought(), thought()], Icon::Brain),
        (vec![command(), surface("computer")], Icon::Computer),
    ] {
        let text = format!("{items:?}");
        assert_eq!(icon_of(items), wanted, "{text}");
    }
}
