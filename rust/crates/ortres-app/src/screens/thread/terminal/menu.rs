//! What a right click in a terminal offers (`terminalContextMenuItems`).

use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::strings;
use super::view::TerminalView;
use crate::data::TERMINAL_OPERATE;
use crate::live::commands::holds;

pub fn items(menu: PopupMenu, view: &Entity<TerminalView>, cx: &App) -> PopupMenu {
    let held = view.read(cx);
    let (selected, takes_input) = (held.has_selection(), held.takes_input());
    // A sign-in's screen has no thread to quote to.
    let quotes = !held.is_relayed();
    let item = |label: &'static str, run: fn(&mut TerminalView, &mut Context<TerminalView>)| {
        let view = view.clone();
        PopupMenuItem::new(label).on_click(move |_, window, cx| {
            view.update(cx, |view, cx| {
                run(view, cx);
                // The menu had the keyboard.
                view.focus(window, cx);
            });
        })
    };
    let menu = menu.when(quotes, |menu| {
        let quote = item(strings::ADD_TO_CHAT, |view, cx| view.quote(cx));
        menu.item(quote.disabled(!selected))
    });
    menu.item(
        item(strings::COPY, |view, cx| {
            view.copy(cx);
        })
        .disabled(!selected),
    )
    .item(
        item(strings::PASTE, |view, cx| view.paste(cx))
            .disabled(!takes_input || !holds(cx, TERMINAL_OPERATE)),
    )
    .item(item(strings::SELECT_ALL, |view, cx| view.select_all(cx)))
    .item(item(strings::JUMP_TO_LATEST, |view, cx| {
        view.jump_to_latest(cx)
    }))
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use std::cell::RefCell;
    use std::pin::Pin;
    use std::rc::Rc;
    use std::sync::{Arc, Mutex};

    use gpui_kit::TestAppContext;
    use gpui_kit::test::TestWindowExt as _;
    use ortres_client::connection::{ConnectionStatus, RpcError, RpcStream};
    use serde_json::{Value, json};

    use super::super::view::{Launch, Quoted};
    use super::*;
    use crate::data::{Data, EnvironmentTransport, LOCAL_ENVIRONMENT};
    use crate::live::Live;
    use crate::theme::{Theme, apply_to_gpui_kit};

    type Reply<T> = Pin<Box<dyn Future<Output = Result<T, RpcError>> + Send>>;

    /// A server with two editors that accepts every call.
    #[derive(Default)]
    struct Server(Mutex<Vec<(String, Value)>>);

    impl EnvironmentTransport for Server {
        fn status(&self) -> ConnectionStatus {
            ConnectionStatus::Connected
        }
        fn server_config(&self) -> Option<Arc<Value>> {
            Some(Arc::new(json!({"availableEditors": ["vscode", "zed"]})))
        }
        fn call(&self, method: String, payload: Value) -> Reply<Value> {
            self.0.lock().unwrap().push((method, payload));
            Box::pin(async { Ok(Value::Null) })
        }
        fn subscribe(&self, _: String, _: Value) -> Reply<RpcStream> {
            Box::pin(std::future::pending())
        }
    }

    impl Server {
        fn asked(&self, method: &str) -> Vec<Value> {
            let calls = self.0.lock().unwrap();
            let calls = calls.iter().filter(|(asked, _)| asked == method);
            calls.map(|(_, payload)| payload.clone()).collect()
        }
    }

    struct Opened {
        server: Arc<Server>,
        view: Entity<TerminalView>,
        window: AnyWindowHandle,
        _runtime: tokio::runtime::Runtime,
    }

    /// A terminal in `/work` that shows `output`, in a window of its own.
    fn terminal(output: &str, cx: &mut TestAppContext) -> Opened {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let server = Arc::new(Server::default());
        let data = Data::new(runtime.handle(), || {});
        data.add_transport(LOCAL_ENVIRONMENT, server.clone(), None);
        cx.update(|cx| {
            gpui_kit::init(cx);
            apply_to_gpui_kit(&Theme::light(), cx);
            cx.set_global(Live::with_data(Arc::new(data)));
        });
        let launch = Launch {
            thread_id: "t".into(),
            terminal_id: "term-1".into(),
            cwd: "/work".into(),
            worktree_path: None,
            env: Value::Null,
        };
        let mut held = None;
        let window = cx.add_window(|window, cx| {
            let view = cx.new(|cx| {
                let mut view = TerminalView::new(launch, true, cx);
                view.show_recorded(output, cx);
                view
            });
            held = Some(view.clone());
            gpui_kit::component::Root::new(view, window, cx)
        });
        draw(window.into(), cx);
        Opened {
            server,
            view: held.unwrap(),
            window: window.into(),
            _runtime: runtime,
        }
    }

    fn draw(window: AnyWindowHandle, cx: &mut TestAppContext) {
        cx.run_until_parked();
        cx.update_window(window, |_, window, cx| window.render_frame(cx))
            .unwrap();
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn a_click_on_a_path_opens_it_in_the_editor(cx: &mut TestAppContext) {
        let opened = terminal("src/main.rs:12:5: error", cx);
        cx.update(|cx| {
            crate::live::save_preferences(cx, &[("lastEditor", json!("zed"))]).unwrap();
        });
        let at = point(px(12.), px(12.));
        let mut visual = gpui_kit::VisualTestContext::from_window(opened.window, cx);
        let held = visual.read(Modifiers::secondary_key);
        visual.simulate_click(at, held);
        visual.run_until_parked();
        assert_eq!(
            opened.server.asked("shell.openInEditor"),
            [json!({"cwd": "/work/src/main.rs:12:5", "editor": "zed"})]
        );
    }

    #[gpui_kit::test]
    fn a_right_click_offers_to_paste(cx: &mut TestAppContext) {
        let opened = terminal("ready", cx);
        let window = opened.window;
        cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string("ls".into())));
        let mut visual = gpui_kit::VisualTestContext::from_window(window, cx);
        visual.simulate_mouse_down(
            point(px(40.), px(40.)),
            MouseButton::Right,
            Modifiers::default(),
        );
        draw(window, cx);
        cx.simulate_keystrokes(window, "down enter");
        draw(window, cx);
        let sent = opened.server.asked("terminal.write");
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert_eq!(sent[0]["data"], "ls");
    }

    const TAKES_MOUSE: &str = "\x1b[?1000h\x1b[?1006hready";

    fn right_click(window: AnyWindowHandle, held: Modifiers, cx: &mut TestAppContext) {
        let at = point(px(40.), px(40.));
        let mut visual = gpui_kit::VisualTestContext::from_window(window, cx);
        visual.simulate_mouse_down(at, MouseButton::Right, held);
        visual.simulate_mouse_up(at, MouseButton::Right, held);
        draw(window, cx);
    }

    fn typed(opened: &Opened) -> Vec<String> {
        let sent = opened.server.asked("terminal.write");
        let data = sent.iter().filter_map(|it| it["data"].as_str());
        data.map(str::to_owned).collect()
    }

    #[gpui_kit::test]
    fn a_right_click_is_the_programs_once_it_asked_for_the_mouse(cx: &mut TestAppContext) {
        let opened = terminal(TAKES_MOUSE, cx);
        cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string("ls".into())));
        right_click(opened.window, Modifiers::default(), cx);
        cx.simulate_keystrokes(opened.window, "down enter");
        draw(opened.window, cx);
        let sent = typed(&opened).concat();
        assert!(sent.starts_with("\x1b[<2;"), "{sent:?}");
        assert!(!sent.contains("ls"), "{sent:?}");
    }

    #[gpui_kit::test]
    fn shift_opens_the_menu_over_a_program_that_takes_the_mouse(cx: &mut TestAppContext) {
        let opened = terminal(TAKES_MOUSE, cx);
        cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string("ls".into())));
        right_click(opened.window, Modifiers::shift(), cx);
        cx.simulate_keystrokes(opened.window, "down enter");
        draw(opened.window, cx);
        assert_eq!(typed(&opened), ["ls"]);
    }

    #[gpui_kit::test]
    fn all_of_the_output_can_be_selected_and_added_to_the_message(cx: &mut TestAppContext) {
        // More lines than the screen has rows.
        let output: Vec<String> = (1..=200).map(|line| format!("line {line}")).collect();
        let opened = terminal(&output.join("\r\n"), cx);
        let quoted = Rc::new(RefCell::new(Vec::new()));
        let heard = quoted.clone();
        cx.update(|cx| {
            cx.subscribe(&opened.view, move |_, record: &Quoted, _| {
                heard.borrow_mut().push(record.0.clone());
            })
            .detach();
        });
        cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string("ls".into())));
        // Without a selection the first entry that can be chosen is Paste, then Select all.
        right_click(opened.window, Modifiers::default(), cx);
        cx.simulate_keystrokes(opened.window, "down down enter");
        draw(opened.window, cx);
        right_click(opened.window, Modifiers::default(), cx);
        cx.simulate_keystrokes(opened.window, "down enter");
        draw(opened.window, cx);
        let quoted = quoted.borrow();
        let [record] = quoted.as_slice() else {
            panic!("{quoted:?}");
        };
        assert_eq!(record["kind"], "terminal");
        assert_eq!(record["label"], "Terminal 1 lines 1-200");
        assert_eq!(record["text"], output.join("\n"));
        assert!(typed(&opened).is_empty());
    }
}
