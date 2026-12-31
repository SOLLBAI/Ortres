//! What a right click in a terminal offers (`terminalContextMenuItems`).

use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::*;

use super::strings;
use super::view::TerminalView;
use crate::data::TERMINAL_OPERATE;
use crate::live::commands::holds;

pub fn items(menu: PopupMenu, view: &Entity<TerminalView>, cx: &App) -> PopupMenu {
    let held = view.read(cx);
    let (selected, takes_input) = (held.has_selection(), held.takes_input());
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
    .item(item(strings::JUMP_TO_LATEST, |view, cx| {
        view.jump_to_latest(cx)
    }))
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use std::pin::Pin;
    use std::sync::{Arc, Mutex};

    use gpui_kit::TestAppContext;
    use gpui_kit::test::TestWindowExt as _;
    use ortres_client::connection::{ConnectionStatus, RpcError, RpcStream};
    use serde_json::{Value, json};

    use super::super::view::Launch;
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
        let window = cx.add_window(|window, cx| {
            let view = cx.new(|cx| {
                let mut view = TerminalView::new(launch, true, cx);
                view.show_recorded(output, cx);
                view
            });
            gpui_kit::component::Root::new(view, window, cx)
        });
        draw(window.into(), cx);
        Opened {
            server,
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
}
