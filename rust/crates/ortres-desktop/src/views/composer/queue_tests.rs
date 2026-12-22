//! The waiting messages, and the prompts of before.

use eframe::egui::{Key, Modifiers};
use ortres_client::store::{Row, ThreadState};
use ortres_client::thread_commands::{CommandError, QueuedAction};
use ortres_client::thread_workflows::{QueuedRun, ThreadQueue};
use ortres_shared::composer_context_references::ATTACHMENT_ONLY_BOOTSTRAP_PROMPT;
use serde_json::{Value, json};
use std::sync::Arc;

use super::backend::Reply;
use super::tests::{Window, press, release, shows, text, thread};
use super::thread_info::tests::projection;

const ALT: Modifiers = Modifiers::ALT;

fn command_shift() -> Modifiers {
    Modifiers::CTRL | Modifiers::COMMAND | Modifiers::SHIFT
}

fn run(id: &str, message: Value) -> QueuedRun {
    QueuedRun {
        run_id: id.to_owned(),
        fresh_context: false,
        model_selection: Some(json!({"model": "own"})),
        message: Some(Row::from(message)),
    }
}

fn binding(command: &str, key: &str, [shift, alt, modifier]: [bool; 3]) -> Value {
    json!({"command": command, "shortcut": {"key": key, "metaKey": false, "ctrlKey": false,
        "shiftKey": shift, "altKey": alt, "modKey": modifier}})
}

/// A running turn with these messages behind it.
fn window(runs: Vec<QueuedRun>) -> Window {
    let mut window = Window::new();
    let mut config = (*window.backend.config).clone();
    config["keybindings"] = json!([
        binding("thread.steerQueuedMessage", "enter", [true, false, true]),
        binding("thread.editQueuedMessage", "arrowup", [false, true, false]),
    ]);
    window.backend.config = Arc::new(config);
    let info = window.info();
    info.running = true;
    info.active_run = Some("active".to_owned());
    info.queue = ThreadQueue {
        active_run: Some("active".to_owned()),
        runs,
        can_promote_to_steer: true,
        ..ThreadQueue::default()
    };
    window.settle();
    window
}

fn two() -> Vec<QueuedRun> {
    vec![
        run("one", json!({"id": "m1", "text": "một"})),
        run(
            "two",
            json!({"id": "m2", "text": "hai", "followsThreadSelection": true}),
        ),
    ]
}

fn enter(window: &mut Window) {
    window.feed(vec![press(Key::Enter), release(Key::Enter)]);
}

fn answer_edit(window: &mut Window, result: Result<(), CommandError>) {
    let (edit, mailbox) = window.backend.edits.borrow_mut().remove(0);
    let key = edit.key;
    mailbox.post(Reply::Edited { key, result });
    window.settle();
}

fn box_text(window: &Window) -> String {
    let key = window.composer.active_key();
    let draft = window.composer.drafts.get(&key);
    draft.map(|draft| draft.text.clone()).unwrap_or_default()
}

#[test]
fn queued_messages_can_be_sent_on_or_removed() {
    let mut window = window(two());
    let output = window.settle();
    assert!(shows(&output, "2 queued messages"));
    assert!(shows(&output, "một") && shows(&output, "hai"));
    window.click(("queued-send".to_owned(), 1usize));
    let steer = QueuedAction::Promote {
        target_run_id: "active".to_owned(),
    };
    assert_eq!(window.backend.queued.borrow()[0].0, "two");
    assert_eq!(window.backend.queued.borrow()[0].1, steer);
    // One at a time.
    window.click(("queued-remove".to_owned(), 0usize));
    assert_eq!(window.backend.queued.borrow().len(), 1);
    let (run_id, action, mailbox) = window.backend.queued.borrow_mut().remove(0);
    let key = window.key();
    mailbox.post(Reply::Queued {
        key,
        run_id,
        action,
        result: Err(CommandError::NotConnected),
    });
    window.settle();
    assert!(window.notice().starts_with("Could not send queued message"));
    window.click(("queued-remove".to_owned(), 0usize));
    assert_eq!(window.backend.queued.borrow()[0].0, "one");
    assert_eq!(window.backend.queued.borrow()[0].1, QueuedAction::Cancel);
}

#[test]
fn many_queued_messages_collapse() {
    let runs = (0..4).map(|n| {
        run(
            &n.to_string(),
            json!({"id": "m", "text": format!("số {n}")}),
        )
    });
    let mut window = window(runs.collect());
    let output = window.settle();
    assert!(shows(&output, "số 1") && !shows(&output, "số 2"));
    assert!(shows(&output, "Show all 4 queued"));
    window.composer.queue_view.show_all = true;
    let output = window.settle();
    assert!(shows(&output, "số 3") && shows(&output, "Show fewer"));
}

#[test]
fn the_shortcut_sends_the_first_even_from_outside_the_box() {
    let mut window = window(two());
    window.info().queue.can_send_now = true;
    window.ctx.memory_mut(|memory| memory.stop_text_input());
    window.chord(Key::Enter, command_shift());
    assert_eq!(window.backend.queued.borrow()[0].0, "one");
    assert_eq!(window.backend.queued.borrow()[0].1, QueuedAction::Start);
}

#[test]
fn a_queued_message_is_rewritten_beside_the_draft_of_the_thread() {
    let mut window = window(two());
    window.feed(vec![text("nháp")]);
    // With the caret inside the text the key belongs to the caret.
    window.chord(Key::ArrowUp, ALT);
    assert!(window.composer.editing().is_none());
    window.feed(vec![press(Key::Home)]);
    window.chord(Key::ArrowUp, ALT);
    assert_eq!(box_text(&window), "hai");
    let output = window.settle();
    assert!(shows(&output, "Editing in the composer"));
    window.feed(vec![press(Key::End), text(" ba")]);
    // Another thread and back.
    window.screen = thread("b");
    window.settle();
    assert_eq!(box_text(&window), "");
    let info = window.info().clone();
    window.screen = thread("a");
    window.settle();
    assert!(info.queue.runs.is_empty());
    assert_eq!(window.draft().text, "nháp");
}

#[test]
fn saving_an_edit_keeps_what_the_box_does_not_show() {
    let message = json!({"id": "m1", "text": ATTACHMENT_ONLY_BOOTSTRAP_PROMPT,
    "attachments": [{"type": "image", "id": "file", "name": "a.png", "mimeType": "image/png",
        "sizeBytes": 2048}],
    "context": {"version": 1, "records": [
        {"kind": "image", "contextId": "c1", "attachmentId": "file"},
        {"kind": "image", "contextId": "c2", "attachmentId": "gone"},
    ]}});
    let mut window = window(vec![run("one", message)]);
    window.click(("queued-edit".to_owned(), 0usize));
    assert_eq!(box_text(&window), "");
    let output = window.settle();
    assert!(shows(&output, "a.png"));
    enter(&mut window);
    {
        let edits = window.backend.edits.borrow();
        let edit = &edits[0].0;
        assert_eq!((&*edit.thread_id, &*edit.run_id), ("a", "one"));
        assert_eq!(edit.text, ATTACHMENT_ONLY_BOOTSTRAP_PROMPT);
        assert_eq!(edit.attachments[0].stored.as_ref().unwrap()["id"], "file");
        assert_eq!(edit.context.len(), 1);
        assert_eq!(edit.model_selection, Some(json!({"model": "own"})));
    }
    answer_edit(&mut window, Err(CommandError::NotConnected));
    let key = window.composer.active_key();
    let notice = window.composer.drafts[&key].notice.as_ref();
    let notice = notice.unwrap().text(&crate::i18n::I18n::default());
    assert!(notice.starts_with("Could not save the edited queued message."));
    // Ctrl+Enter also sends it on. Text written meanwhile stays open.
    window.feed(vec![text("xem")]);
    window.chord(Key::Enter, Modifiers::CTRL | Modifiers::COMMAND);
    window.feed(vec![text("!")]);
    answer_edit(&mut window, Ok(()));
    assert_eq!(box_text(&window), "xem!");
    window.chord(Key::Enter, Modifiers::CTRL | Modifiers::COMMAND);
    answer_edit(&mut window, Ok(()));
    assert!(window.composer.editing().is_none());
    assert_eq!(window.backend.queued.borrow()[0].0, "one");
}

#[test]
fn an_edit_of_a_message_that_started_moves_to_the_empty_draft() {
    for (draft, expected) in [("", "hai!"), ("nháp", "nháp")] {
        let mut window = window(two());
        window.feed(vec![text(draft), press(Key::Home)]);
        window.chord(Key::ArrowUp, ALT);
        window.feed(vec![press(Key::End), text("!")]);
        window.info().queue.runs.pop();
        window.settle();
        assert_eq!(window.draft().text, expected);
        assert!(
            window
                .notice()
                .starts_with("Queued message is no longer queued")
        );
    }
    let mut window = window(two());
    window.chord(Key::ArrowUp, ALT);
    window.info().queue.runs.pop();
    window.settle();
    assert!(window.composer.editing().is_none());
    assert_eq!(window.notice(), "");
}

fn with_history(messages: Value) -> Window {
    let mut window = Window::new();
    let rows = messages.as_array().unwrap();
    let items = rows.iter().enumerate().map(|(index, message)| {
        let mut item = message.clone();
        item["type"] = json!("user_message");
        item["id"] = json!(format!("item-{index}"));
        item["messageId"] = json!(format!("message-{index}"));
        item
    });
    let state = ThreadState {
        projection: Some(projection(json!([]), json!({}), items.collect())),
        ..ThreadState::default()
    };
    window.composer.opened.as_mut().unwrap().seen = Some(Arc::new(state));
    window
}

#[test]
fn arrows_walk_through_the_messages_the_user_sent() {
    let mut window = with_history(json!([
        {"text": "đầu tiên"},
        {"text": "của agent", "createdBy": "agent"},
        {"text": "dòng một\ndòng hai"},
    ]));
    let up = |window: &mut Window| window.feed(vec![press(Key::ArrowUp)]);
    let down = |window: &mut Window| window.feed(vec![press(Key::ArrowDown)]);
    up(&mut window);
    assert_eq!(window.draft().text, "dòng một\ndòng hai");
    // The caret first has to reach the first line.
    up(&mut window);
    assert_eq!(window.draft().text, "dòng một\ndòng hai");
    up(&mut window);
    assert_eq!(window.draft().text, "đầu tiên");
    up(&mut window);
    assert_eq!(window.draft().text, "đầu tiên");
    down(&mut window);
    assert_eq!(window.draft().text, "dòng một\ndòng hai");
    down(&mut window);
    assert_eq!(window.draft().text, "");
    // Text of the user's own is never replaced.
    window.feed(vec![text("của tôi")]);
    up(&mut window);
    assert_eq!(window.draft().text, "của tôi");
    window.feed(vec![press(Key::Enter)]);
    assert_eq!(window.sent(), ["của tôi"]);
}
