use core::prelude::v1::test;

use super::*;
use crate::screens::thread::page::PanelTab;

#[test]
fn a_thread_shows_what_its_terminal_or_agent_started() {
    let ports =
        |thread: &str| -> Vec<u64> { of_thread(&fixture(), thread).iter().map(port).collect() };
    assert_eq!(ports("thread-1"), [5173, 8080]);
    assert_eq!(ports("thread-2"), [9000]);
    assert!(ports("thread-3").is_empty());
}

#[test]
fn more_servers_come_a_page_at_a_time_and_then_fold() {
    assert_eq!(next_count(4, 9), 8);
    assert_eq!(next_count(8, 9), 12);
    assert_eq!(next_count(12, 9), 4);
}

#[test]
fn only_a_server_on_this_computer_shares_its_localhost() {
    assert!(is_local("http://127.0.0.1:3773"));
    assert!(is_local("http://localhost:3773/"));
    assert!(!is_local("https://studio.example.test:443"));
}

#[gpui_kit::test]
fn a_server_opens_in_a_page_this_app_can_show(cx: &mut gpui_kit::TestAppContext) {
    let app = crate::screens::thread::panel::tests::open_panel(
        None,
        |method, _| match method {
            "preview.open" => Ok(json!({ "tabId": "c", "runtime": "server" })),
            _ => Ok(Value::Null),
        },
        cx,
    );
    // Held: the answer of the server goes to it.
    let _view = cx
        .update_window(app.window, |_, window, cx| {
            let view = cx.new(|cx| ServersView::new(app.context.clone(), false, cx));
            view.update(cx, |view, cx| {
                let server = json!({ "url": "http://localhost:5173" });
                view.open(&server, false, window, cx);
            });
            view
        })
        .unwrap();
    app.draw(cx);
    let calls = app.server.calls.lock().unwrap();
    let opened = calls.iter().find(|call| call.0 == "preview.open").unwrap();
    assert_eq!(opened.1["url"], "http://localhost:5173");
    assert_eq!(opened.1["runtime"], "server");
    assert_eq!(opened.1["viewport"], json!({ "_tag": "fill" }));
    assert_eq!(opened.1["profileId"], "default");
    app.panel.read_with(cx, |panel, _| {
        let page = PanelTab::Page { id: "c".to_owned() };
        assert_eq!(panel.tabs.current(), Some(&page));
    });
}
