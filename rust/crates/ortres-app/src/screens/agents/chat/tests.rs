use core::prelude::v1::test;

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::*;
use serde_json::Value;

use super::*;
use crate::screens::agents::recorded_workspace;

struct Opened {
    workspace: Entity<Workspace>,
    chat: Entity<Chat>,
}

fn open(
    change: impl FnOnce(&mut Value) + 'static,
    cx: &mut TestAppContext,
) -> (Opened, &mut VisualTestContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
    });
    let workspace = cx.new(|_| recorded_workspace());
    let held = workspace.clone();
    let change = std::cell::Cell::new(Some(change));
    workspace.update(cx, |workspace, cx| {
        workspace.edit(
            move |doc| {
                if let Some(change) = change.take() {
                    change(doc);
                }
            },
            cx,
        );
    });
    let (chat, cx) = cx.add_window_view(|window, cx| {
        Chat::new(held, Conversation::Team("team-shop".to_owned()), window, cx)
    });
    cx.simulate_resize(size(px(900.), px(700.)));
    (Opened { workspace, chat }, cx)
}

fn write(chat: &Entity<Chat>, words: &str, cx: &mut VisualTestContext) {
    let words = words.to_owned();
    cx.update(|window, cx| {
        let input = chat.read(cx).input.clone();
        input.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
    });
    cx.simulate_input(&words);
    cx.run_until_parked();
}

fn log(opened: &Opened, cx: &mut VisualTestContext) -> Vec<Value> {
    opened.workspace.read_with(cx, |workspace, _| {
        document::messages(workspace.doc(), "team-shop").to_vec()
    })
}

#[gpui_kit::test]
fn the_chat_jump_buttons_stack_beside_the_messages(cx: &mut TestAppContext) {
    let (opened, cx) = open(|_| {}, cx);
    cx.simulate_resize(size(px(600.), px(320.)));
    opened.chat.update(cx, |chat, cx| {
        chat.rows.state.scroll_to(ListOffset {
            item_ix: 1,
            offset_in_item: px(0.),
        });
        cx.notify();
    });
    for _ in 0..3 {
        opened.chat.update(cx, |_, cx| cx.notify());
        cx.update(|window, cx| window.render_frame(cx));
    }
    let viewport = opened.chat.read_with(cx, |chat, _| {
        assert!(chat.rows.state.max_offset_for_scrollbar().y > px(0.));
        chat.rows.state.viewport_bounds()
    });
    let (up, down) = cx.update(|window, _| {
        (
            window.find("chat-first").bounds(),
            window.find("chat-latest").bounds(),
        )
    });
    assert_eq!(up.right(), down.right());
    assert!(up.bottom() < down.top());
    assert!(up.left() >= viewport.right());
    assert!(down.left() >= viewport.right());
}

#[gpui_kit::test]
fn a_team_reply_opens_its_workflow_in_design_and_can_show_its_code(cx: &mut TestAppContext) {
    let (opened, cx) = open(
        |doc| {
            doc["messages"]["team-shop"] = json!([{
                "id": "proposed-workflow",
                "role": "agent",
                "senderId": "mia",
                "at": "2027-01-01T10:00:00.000Z",
                "text": "Proposed workflow:\n\n```mermaid\nflowchart LR\n  mia[Maker] -->|delegates| leo[Reviewer]\n  %% prompt leo: Check results before reporting.\n```",
            }]);
        },
        cx,
    );
    let before = opened
        .workspace
        .read_with(cx, |workspace, _| workspace.doc().clone());
    cx.run_until_parked();
    cx.update(|window, cx| window.render_frame(cx));
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.render_frame(cx);
        let _ = window.find("workflow-node-mia").bounds();
        let _ = window.find("workflow-node-leo").bounds();
        window.click("team-workflow-display-1", cx);
    });
    cx.update(|window, cx| {
        window.render_frame(cx);
        let _ = window.find("team-workflow-code").bounds();
        window.click("team-workflow-display-0", cx);
    });
    cx.update(|window, cx| {
        window.render_frame(cx);
        let _ = window.find("workflow-canvas").bounds();
    });
    opened
        .workspace
        .read_with(cx, |workspace, _| assert_eq!(workspace.doc(), &before));
}

#[gpui_kit::test]
fn a_message_waits_for_the_manager(cx: &mut TestAppContext) {
    let (opened, cx) = open(|_| {}, cx);
    write(&opened.chat, "Ship it", cx);
    cx.update(|window, cx| opened.chat.update(cx, |chat, cx| chat.send(window, cx)));
    let messages = log(&opened, cx);
    let sent = messages.last().cloned().unwrap_or_default();
    assert_eq!(sent["text"], "Ship it");
    assert_eq!(sent["recipientId"], "mia");
    assert_eq!(sent["pending"], true);
    assert_eq!(opened.chat.read_with(cx, |chat, cx| chat.draft(cx)), "");
}

#[gpui_kit::test]
fn copies_the_body_of_user_and_agent_messages(cx: &mut TestAppContext) {
    let (_, cx) = open(
        |doc| {
            let log = doc["messages"]["team-shop"].as_array_mut().unwrap();
            log.extend([
                json!({
                    "id": "copy-user", "role": "user", "text": "hello",
                    "at": "2027-01-01T10:00:00.000Z", "visibility": "group",
                }),
                json!({
                    "id": "copy-agent", "role": "agent", "senderId": "mia",
                    "text": "Done: **PR ready**",
                    "at": "2027-01-01T10:01:00.000Z", "visibility": "group",
                }),
            ]);
        },
        cx,
    );
    for (id, expected) in [
        ("team-chat-copy-copy-user", "hello"),
        ("team-chat-copy-copy-agent", "Done: **PR ready**"),
    ] {
        cx.update(|window, cx| {
            window.render_frame(cx);
            window.click(id, cx);
            assert_eq!(
                cx.read_from_clipboard()
                    .and_then(|item| item.text())
                    .as_deref(),
                Some(expected)
            );
        });
    }
}

#[gpui_kit::test]
fn dragging_over_a_user_bubble_copies_only_the_selected_text(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
    });
    let workspace = cx.new(|_| recorded_workspace());
    workspace.update(cx, |workspace, cx| {
        workspace.edit(
            |doc| {
                doc["messages"]["team-shop"] = json!([{
                    "id": "partial", "role": "user", "text": "hello world and more",
                    "at": "2027-01-01T10:00:00.000Z", "visibility": "group",
                }]);
            },
            cx,
        );
    });
    let (_, cx) = cx.add_window_view(move |window, cx| {
        let chat = cx.new(|cx| {
            Chat::new(
                workspace,
                Conversation::Team("team-shop".into()),
                window,
                cx,
            )
        });
        component::Root::new(chat, window, cx)
    });
    cx.simulate_resize(size(px(900.), px(700.)));
    cx.update(|window, cx| {
        window.render_frame(cx);
        let bounds = window.find("team-chat-select-partial").bounds();
        let from = point(bounds.left() + px(1.), bounds.center().y);
        let to = point(bounds.left() + px(34.), bounds.center().y);
        window.drag(from, to, cx);
        window.render_frame(cx);
        window.press(
            if cfg!(target_os = "macos") {
                "cmd-c"
            } else {
                "ctrl-c"
            },
            cx,
        );
        let selected = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .unwrap();
        assert!(selected.starts_with("hell"), "{selected:?}");
        assert_ne!(selected, "hello world and more");
    });
}

#[gpui_kit::test]
fn a_question_of_the_manager_is_answered_in_the_chat(cx: &mut TestAppContext) {
    let ask = |doc: &mut Value| {
        let log = doc["messages"]["team-shop"].as_array_mut().unwrap();
        log.push(json!({
            "id": "asks", "role": "agent", "senderId": "mia", "at": "2027-01-01T10:00:00.000Z",
            "text": "I recommend the first.", "visibility": "group", "forUser": true,
            "ask": { "question": "Which database?", "options": ["Postgres", "SQLite"] },
        }));
    };
    let (opened, cx) = open(ask, cx);
    cx.run_until_parked();
    let offers = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            window.render_frame(cx);
            window.try_find("chat-option-asks-1").is_some()
        })
    };
    assert!(offers(cx));
    let has_field = |cx: &mut VisualTestContext| {
        opened
            .chat
            .read_with(cx, |chat, _| chat.answers.contains_key("asks"))
    };
    assert!(has_field(cx));
    opened.workspace.update(cx, |workspace, cx| {
        workspace.edit(
            |doc| {
                if let Some(message) = doc["messages"]["team-shop"]
                    .as_array_mut()
                    .unwrap()
                    .last_mut()
                {
                    message["ask"]["answer"] = json!("SQLite");
                }
            },
            cx,
        );
    });
    cx.run_until_parked();
    assert!(!has_field(cx));
    assert!(!offers(cx));
}

#[gpui_kit::test]
fn a_client_that_may_only_read_sends_nothing(cx: &mut TestAppContext) {
    let (opened, cx) = open(|_| {}, cx);
    let before = log(&opened, cx).len();
    write(&opened.chat, "Ship it", cx);
    opened.workspace.update(cx, |workspace, _| {
        workspace.show_phase(crate::screens::agents::workspace::Phase::Loading)
    });
    cx.update(|window, cx| opened.chat.update(cx, |chat, cx| chat.send(window, cx)));
    assert_eq!(log(&opened, cx).len(), before);
}

#[gpui_kit::test]
fn the_unsent_text_is_there_when_the_chat_opens_again(cx: &mut TestAppContext) {
    let (opened, cx) = open(|_| {}, cx);
    write(&opened.chat, "Half a thought", cx);
    let workspace = opened.workspace.clone();
    let again = cx.update(|window, cx| {
        cx.new(|cx| {
            Chat::new(
                workspace,
                Conversation::Team("team-shop".to_owned()),
                window,
                cx,
            )
        })
    });
    assert_eq!(
        again.read_with(cx, |chat, cx| chat.draft(cx)),
        "Half a thought"
    );
}

#[gpui_kit::test]
fn a_team_can_move_once_the_added_folder_is_a_project(cx: &mut TestAppContext) {
    let (opened, cx) = open(|_| {}, cx);
    let known = opened.workspace.read_with(cx, |workspace, _| {
        let project = workspace.projects().last().unwrap();
        project.id.clone()
    });
    let add = |id: &str, cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            opened.chat.update(cx, |chat, cx| {
                chat.added = Some(id.to_owned());
                chat.follow(window, cx);
                chat.confirm.is_some()
            })
        })
    };
    assert!(!add("not-there-yet", cx));
    assert!(add(&known, cx));
    opened
        .chat
        .read_with(cx, |chat, _| assert!(chat.added.is_none()));
}

#[gpui_kit::test]
fn a_changed_model_counts_from_the_next_message(cx: &mut TestAppContext) {
    let (opened, cx) = open(|_| {}, cx);
    let workspace = opened.workspace.clone();
    let chat = cx.update(|window, cx| {
        cx.new(|cx| Chat::new(workspace, Conversation::Agent("docs".into()), window, cx))
    });
    let note = |cx: &mut VisualTestContext| {
        chat.read_with(cx, |chat, cx| {
            let doc = chat.workspace.read(cx).doc();
            chat.model_note(document::agent(doc, "docs").unwrap(), cx)
        })
    };
    assert_eq!(note(cx), None);
    opened.workspace.update(cx, |workspace, cx| {
        workspace.update_agent("docs", json!({ "model": "another" }), cx);
    });
    assert_eq!(note(cx), Some(s::APPLIES_NEXT));
}
