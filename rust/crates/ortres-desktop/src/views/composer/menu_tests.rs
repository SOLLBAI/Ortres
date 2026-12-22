//! The `/`, `$` and `#` menus, and what the commands of `/` do.

use eframe::egui::{Key, Modifiers};
use ortres_client::composer_dispatch::ComposerDispatchMode;
use ortres_client::thread_commands::CommandError;
use serde_json::{Value, json};
use std::sync::Arc;

use super::backend::Reply;
use super::tests::{Window, press, release, shows, text};

fn provider(cwd: Option<&str>) -> Value {
    let skills = json!([
        {"name": "review", "path": "/s/review", "scope": "user", "enabled": true,
            "description": "Reviews the diff"},
        {"name": "deploy", "path": "/s/deploy", "scope": "repo", "enabled": true,
            "displayName": "Ship it", "shortDescription": "Puts it live"},
        {"name": "off", "path": "/s/off", "scope": "repo", "enabled": false},
    ]);
    let commands = json!([
        {"name": "compact"},
        {"name": "init", "description": "Writes AGENTS.md"},
        {"name": "clear", "description": "The provider's own"},
    ]);
    let mut provider = json!({"instanceId": "codex", "driver": "codex", "enabled": true,
        "installed": true, "status": "ready", "models": [],
        "skills": skills, "slashCommands": commands});
    if let Some(cwd) = cwd {
        provider["workspaceSnapshots"] = json!([{"cwd": cwd, "checkedAt": "2099-01-01T00:00:00Z",
            "slashCommands": commands, "skills": [skills[0]]}]);
    }
    provider
}

/// A thread of a provider with skills and commands, after one message.
fn window(cwd: Option<&str>) -> Window {
    let mut window = Window::new();
    window.backend.config = Arc::new(json!({
        "environment": {"capabilities": {"freshContext": true}},
        "providers": [provider(cwd)],
    }));
    let info = window.info();
    info.model_selection = Some(json!({"instanceId": "codex", "model": "m"}));
    info.has_messages = true;
    info.compactable = true;
    window
}

fn labels(window: &Window) -> Vec<&str> {
    window.composer.menu.labels()
}

fn enter(window: &mut Window) {
    window.feed(vec![press(Key::Enter), release(Key::Enter)]);
}

fn erase(window: &mut Window) {
    let all = Modifiers::CTRL | Modifiers::COMMAND;
    window.chord(Key::A, all);
    window.feed(vec![press(Key::Backspace)]);
}

#[test]
fn a_slash_lists_commands_then_skills_and_ranks_what_is_typed() {
    let mut window = window(Some("/work"));
    window.feed(vec![text("/")]);
    assert_eq!(
        labels(&window),
        ["/clear", "/compact", "/init", "/skill:review"]
    );
    let output = window.settle();
    assert!(shows(&output, "Writes AGENTS.md") && shows(&output, "Personal"));
    window.feed(vec![text("in")]);
    assert_eq!(labels(&window)[0], "/init");
    window.feed(vec![press(Key::Tab)]);
    assert_eq!(window.draft().text, "/init ");
    // Later in the message only skills make sense.
    window.feed(vec![text("xem /")]);
    assert_eq!(labels(&window), ["/skill:review"]);
    enter(&mut window);
    assert_eq!(window.draft().text, "/init xem $review ");
    erase(&mut window);
    window.feed(vec![text("/zzzz")]);
    let output = window.settle();
    assert!(shows(&output, "No matching command."));
}

#[test]
fn a_dollar_lists_the_skills_of_the_folder_once_they_are_found() {
    let mut window = window(None);
    window.feed(vec![text("dùng $")]);
    assert_eq!(window.backend.scans.borrow().len(), 1);
    // Until then, those of the machine.
    assert_eq!(labels(&window), ["review", "Ship it"]);
    let (catalog, requested_at, mailbox) = window.backend.scans.borrow_mut().remove(0);
    assert_eq!((&*catalog.instance_id, &*catalog.cwd), ("codex", "/work"));
    mailbox.post(Reply::Scanned {
        catalog,
        requested_at,
        result: Ok(json!({"providers": [provider(Some("/work"))]})),
    });
    window.settle();
    assert_eq!(labels(&window), ["review"]);
    window.click(("composer-menu-row", 0usize));
    assert_eq!(window.draft().text, "dùng $review ");
    window.feed(vec![text("$nothing-like-it")]);
    let output = window.settle();
    assert!(shows(
        &output,
        "No skills found. Try / to browse provider commands."
    ));
    // A second look at the same folder asks nothing.
    assert!(window.backend.scans.borrow().is_empty());
}

fn entry(number: u64, title: &str) -> Value {
    json!({"projectId": "project", "host": "github.com", "repository": "o/r", "number": number,
        "title": title, "url": format!("https://github.com/o/r/pull/{number}"),
        "headBranch": "h", "baseBranch": "main", "state": "open", "isDraft": false,
        "author": "a", "createdAt": "2026-01-01T00:00:00Z", "updatedAt": "2026-01-01T00:00:00Z"})
}

fn answer_list(window: &mut Window, entries: Value) {
    let (target, mailbox) = window.backend.lists.borrow_mut().remove(0);
    let result = Ok(json!({"entries": entries, "errors": []}));
    mailbox.post(Reply::PullRequests { target, result });
    window.settle();
}

#[test]
fn a_hash_lists_pull_requests_and_sends_the_chosen_one_along() {
    let mut window = window(Some("/work"));
    window.info().project_id = "project".to_owned();
    window.composer.opened.as_mut().unwrap().repository = Some("o/r".to_owned());
    window.feed(vec![text("xem #")]);
    let output = window.settle();
    assert!(shows(&output, "Finding pull request..."));
    assert_eq!(window.backend.lists.borrow()[0].0.query, None);
    answer_list(
        &mut window,
        json!([entry(12, "Sửa menu"), entry(7, "Khác")]),
    );
    assert_eq!(labels(&window), ["#12", "#7"]);
    // A number the list has needs no other question; one it lacks is asked for alone.
    window.feed(vec![text("1")]);
    window.wait(0.3);
    assert_eq!(labels(&window), ["#12"]);
    enter(&mut window);
    let link = window.draft().text.clone();
    assert!(link.starts_with("xem [#12](t3-context://v1/"), "{link}");
    enter(&mut window);
    {
        let sent = window.backend.sent.borrow();
        assert_eq!(sent[0].0.context.len(), 1);
        assert_eq!(sent[0].0.context[0]["rangeLabel"], "Sửa menu");
        assert_eq!(sent[0].0.title_seed, "xem #12");
    }
    window.answer_send(Ok(()));
    window.backend.numbers.borrow_mut().clear();
    window.feed(vec![text("#999")]);
    window.wait(0.3);
    if !window.backend.lists.borrow().is_empty() {
        answer_list(&mut window, json!([entry(12, "Sửa menu")]));
        window.wait(0.3);
    }
    assert_eq!(window.backend.numbers.borrow()[0].0.number, 999);
    let (target, mailbox) = window.backend.numbers.borrow_mut().remove(0);
    mailbox.post(Reply::PullRequest {
        target,
        result: Err(CommandError::NotConnected),
    });
    let output = window.settle();
    assert!(shows(&output, "No pull request matches 999."));
}

#[test]
fn a_hash_without_a_repository_says_so() {
    let mut window = window(Some("/work"));
    window.feed(vec![text("#")]);
    let output = window.settle();
    assert!(shows(
        &output,
        "Pull requests are not available for this project."
    ));
    assert!(window.backend.lists.borrow().is_empty());
}

#[test]
fn clear_starts_a_fresh_session_with_the_next_message() {
    let mut window = window(Some("/work"));
    window.info().running = true;
    window.feed(vec![text("/cl")]);
    enter(&mut window);
    assert_eq!(window.draft().text, "");
    assert!(window.draft().fresh_session);
    let output = window.settle();
    assert!(shows(&output, "Your next message starts a fresh session"));
    window.click("composer-keep-session");
    assert!(!window.draft().fresh_session);
    // Typed out it does the same, and a failed send keeps it.
    window.feed(vec![text("/clear")]);
    window.feed(vec![press(Key::Escape)]);
    enter(&mut window);
    assert!(window.sent().is_empty() && window.draft().fresh_session);
    window.feed(vec![text("một")]);
    enter(&mut window);
    {
        let sent = window.backend.sent.borrow();
        assert!(sent[0].0.fresh_context);
        assert_eq!(sent[0].0.mode, ComposerDispatchMode::Queue);
    }
    window.answer_send(Err(CommandError::NotConnected));
    assert!(window.draft().fresh_session);
    enter(&mut window);
    window.answer_send(Ok(()));
    assert!(!window.draft().fresh_session);
    window.feed(vec![text("hai")]);
    enter(&mut window);
    assert!(!window.backend.sent.borrow()[0].0.fresh_context);
}

#[test]
fn compact_is_sent_alone_or_says_why_not() {
    let mut window = window(Some("/work"));
    window.feed(vec![text("/comp")]);
    enter(&mut window);
    assert_eq!(window.sent(), ["/compact"]);
    assert_eq!(window.draft().text, "");
    window.answer_send(Err(CommandError::NotConnected));
    assert!(window.notice().starts_with("Failed to compact context."));
    window.info().running = true;
    window.feed(vec![text("/comp")]);
    let reason = "Wait for the current turn to finish before compacting.";
    let output = window.settle();
    assert!(shows(&output, reason));
    enter(&mut window);
    assert!(window.sent().is_empty());
    assert_eq!(
        window.notice(),
        format!("Can't compact this thread\n{reason}")
    );
}
