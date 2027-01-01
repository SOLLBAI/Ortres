use serde_json::json;

use super::super::labels;
use super::*;

fn shown(item: Value) -> Vec<String> {
    let item = Row::from(item);
    let i18n = I18n;
    let tool = labels::read(&item, Some("/w/app"), &i18n).unwrap();
    let blocks = blocks(&item, &tool, Some("/w/app"), &i18n).into_iter();
    blocks
        .map(|block| match block.name {
            Some(name) => format!("{name} {}", block.text),
            None => block.text.to_string(),
        })
        .collect()
}

#[test]
fn a_command_shows_itself_its_output_and_a_bad_exit() {
    let item = json!({"type": "command_execution", "input": " ls \n", "exitCode": 2,
        "output": "10%\r100%\n\u{1b}[31mred\u{1b}[0m\n"});
    assert_eq!(shown(item), ["ls", "100%\nred\n", "exit 2"]);
    let quiet = json!({"type": "command_execution", "input": "true", "exitCode": 0});
    assert_eq!(shown(quiet), ["true"]);
}

#[test]
fn a_tool_shows_its_arguments_and_result() {
    let item = json!({"type": "dynamic_tool", "toolName": "mcp__linear__find",
        "input": {"query": "bug", "limit": 5, "team": ""},
        "output": {"content": [{"type": "text", "text": "{\"id\":1}"}, {"type": "image", "data": "x"}]}});
    let expected = ["query bug", "limit 5", "team \"\"", "{\"id\":1}\n[image]"];
    assert_eq!(shown(item), expected);
}

#[test]
fn a_file_that_was_read_shows_where_it_is() {
    let item = json!({"type": "dynamic_tool", "toolName": "Read",
        "input": {"file_path": "./src/a.rs"}, "output": "fn main() {}"});
    assert_eq!(shown(item), ["/w/app/src/a.rs", "fn main() {}"]);
}

#[test]
fn a_change_shows_its_files_and_leaves_the_patch_to_the_diff_tab() {
    let change = json!({"type": "file_change", "fileName": "/w/app/a.rs", "status": "completed",
        "updatedAt": "now", "additions": 1200, "deletions": 1,
        "changes": [{"operation": "rename", "oldPath": "b.rs", "path": "a.rs"}]});
    assert_eq!(
        shown(change.clone()),
        ["app/a.rs", "rename b.rs → app/a.rs"]
    );
    let ask = |item: &Value| fetch(&"t".into(), &"i".into(), &Row::from(item.clone()));
    assert_eq!(ask(&change), None);
    assert_eq!(revision(&Row::from(change.clone())), "now");
    let failed = json!({"type": "file_change", "fileName": "a.rs", "status": "failed",
        "diffStr": "no match"});
    assert_eq!(shown(failed.clone()), ["app/a.rs", "no match"]);
    assert_eq!(ask(&failed), None);
}

#[test]
fn asks_only_for_what_was_left_out_and_once_while_it_runs() {
    let ask = |item: Value| fetch(&"t".into(), &"i".into(), &Row::from(item));
    let mut item = json!({"type": "command_execution", "updatedAt": "1", "status": "running"});
    assert_eq!(ask(item.clone()), None);
    item["outputOmitted"] = json!(true);
    assert_eq!(ask(item.clone()).unwrap().revision, "live");
    item["status"] = json!("completed");
    assert_eq!(ask(item).unwrap().revision, "1");
    let summarized = json!({"type": "dynamic_tool", "status": "completed",
        "input": {"truncated": true, "summary": "long"}});
    assert!(ask(summarized).is_some());
}

#[test]
fn an_empty_output_says_so_once_loaded() {
    let item = Row::from(json!({"type": "command_execution", "output": ""}));
    let i18n = I18n;
    assert!(output(&item, &Notes::of_shown(&i18n)).is_empty());
    assert_eq!(
        &*output(&item, &Notes::of_loaded(&i18n))[0].text,
        "No output."
    );
}

#[test]
fn lists_steps_questions_and_search_results() {
    let todo = json!({"type": "todo_list", "steps": [{"status": "completed", "text": "a"},
        {"status": "running", "text": "b"}, {"status": "pending", "text": "c"}]});
    assert_eq!(shown(todo), ["✔ a\n◉ b\n○ c"]);
    let asked = json!({"type": "user_input_request", "questions": [{"question": "Which?",
        "options": [{"label": "A"}, {"label": "B"}]}]});
    assert_eq!(shown(asked), ["Which?\n• A\n• B"]);
    let answered = json!({"type": "user_input_request", "questionAnswer": {"requestId": "q",
        "questionTextById": {"x": "Which?"}, "answers": {"x": ["A", "B"]},
        "attachmentsByQuestionId": {"x": [{"name": "a.png"}]}}});
    assert_eq!(shown(answered), ["Which?", "A, B", "a.png"]);
    let found = json!({"type": "file_search", "pattern": "x", "results": [
        {"fileName": "a.rs", "line": 1, "preview": "x"},
        {"fileName": "b.rs", "line": 2, "column": 4, "preview": "xy"},
        {"fileName": "a.rs", "line": 9, "preview": "x "}]});
    assert_eq!(shown(found), ["app/a.rs\n1: x\n9: x\n\napp/b.rs\n2:4: xy"]);
}

#[test]
fn long_text_is_cut_into_lines() {
    let block = Block::new("a\r\nb\n".repeat(200), Tone::Muted);
    assert_eq!(block.lines.len(), 400);
    assert_eq!(&block.text[block.lines[1].clone()], "b");
    assert!(Block::new("a\nb", Tone::Muted).lines.is_empty());
}

#[test]
fn whatever_has_words_opens() {
    let opens = |item: Value| has_detail(&Row::from(item));
    for item in [
        json!({"type": "reasoning", "text": "No task handed, just answer."}),
        json!({"type": "approval_request", "prompt": "Run it?"}),
        json!({"type": "command_execution", "input": "", "exitCode": 1}),
        json!({"type": "dynamic_tool", "toolName": "Skill", "input": {"skill": "a", "args": "b"}}),
        json!({"type": "dynamic_tool", "toolName": "team", "input": {}, "output": "{}"}),
    ] {
        assert!(opens(item.clone()), "{item}");
    }
    for item in [
        json!({"type": "reasoning", "text": " "}),
        json!({"type": "approval_request"}),
        json!({"type": "dynamic_tool", "toolName": "Skill", "input": {"skill": "a"}}),
        json!({"type": "dynamic_tool", "toolName": "team", "input": {}}),
    ] {
        assert!(!opens(item.clone()), "{item}");
    }
}
