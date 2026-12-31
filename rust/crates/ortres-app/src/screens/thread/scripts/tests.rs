use core::prelude::v1::test;

use gpui_kit::{AppContext as _, TestAppContext};

use super::rules::Draft;
use super::*;
use crate::screens::thread::page::ThreadContext;
use crate::shell::route::Route;
use crate::ui::test_server::Desk;

fn list(name: &str) -> Vec<Value> {
    fixture()[name].as_array().cloned().unwrap_or_default()
}

#[test]
fn a_new_script_gets_a_free_name_that_a_shortcut_can_hold() {
    let scripts = list("scripts");
    assert_eq!(rules::next_id("Type check!", &scripts), "type-check");
    assert_eq!(rules::next_id("test", &scripts), "test-2");
    assert_eq!(rules::next_id("検査", &scripts), "script");
    let long = rules::next_id("Check every single file twice", &scripts);
    assert_eq!(long, "check-every-single-file");
}

#[gpui_kit::test]
fn a_script_opens_its_preview_in_a_page_this_app_can_show(cx: &mut gpui_kit::TestAppContext) {
    let app = crate::screens::thread::panel::tests::open_panel(
        None,
        |method, _| match method {
            "preview.open" => Ok(json!({ "tabId": "c", "runtime": "server" })),
            _ => Ok(Value::Null),
        },
        cx,
    );
    let row = cx
        .update_window(app.window, |_, window, cx| {
            let row = cx.new(|cx| ScriptsRow::new(app.context.clone(), cx));
            row.update(cx, |row, cx| {
                let script = json!({
                    "id": "dev",
                    "name": "Dev",
                    "command": "vp dev",
                    "previewUrl": "http://localhost:5173",
                    "autoOpenPreview": true,
                });
                row.run(&script, window, cx);
            });
            row
        })
        .unwrap();
    app.draw(cx);
    app.draw(cx);
    let calls = app.server.calls.lock().unwrap().clone();
    let opened = calls.iter().find(|call| call.0 == "preview.open").unwrap();
    assert_eq!(opened.1["threadId"], "t");
    assert_eq!(opened.1["url"], "http://localhost:5173");
    assert_eq!(opened.1["runtime"], "server");
    let tabs = app.panel.read_with(cx, |panel, _| panel.tabs().to_vec());
    assert_eq!(tabs, [PanelTab::Page { id: "c".to_owned() }]);
    drop(row);
}

#[test]
fn only_one_script_sets_up_a_worktree() {
    let mut draft = Draft::of(&list("scripts")[2], None);
    draft.on_create = true;
    draft.wait = true;
    let next = rules::with_script(&list("scripts"), "test", &draft);
    assert_eq!(next.len(), 3);
    assert_eq!(next[0]["runOnWorktreeCreate"], json!(false));
    assert_eq!(next[2]["runOnWorktreeCreate"], json!(true));
    assert_eq!(next[2]["async"], json!(false));
}

#[test]
fn an_unchanged_script_is_saved_as_it_was() {
    let scripts = list("scripts");
    for script in &scripts {
        let draft = Draft::of(script, None);
        assert_eq!(
            rules::with_script(&scripts, text(script, "id"), &draft),
            scripts
        );
    }
}

#[test]
fn the_button_runs_the_last_script_or_the_first_started_by_hand() {
    let scripts = list("scripts");
    let id = |last| rules::primary(&scripts, last).map(|script| text(script, "id"));
    assert_eq!(id(None), Some("dev-server"));
    assert_eq!(id(Some("test")), Some("test"));
    assert_eq!(id(Some("gone")), Some("dev-server"));
    assert_eq!(rules::menu_label(&scripts[0]), "Install (setup)");
}

#[test]
fn the_file_offers_only_what_the_project_lacks() {
    let offered = rules::importable(&list("scripts"), &list("fileScripts"));
    assert_eq!(offered.len(), 1);
    assert_eq!(offered[0]["name"], "Lint");
}

fn requests(
    config: &Value,
    scripts: &[Value],
    keybinding: Option<&str>,
    projects: &[(String, Vec<Value>)],
) -> Vec<(&'static str, Value)> {
    Save {
        config,
        project_id: "project-1",
        projects,
        scripts,
        id: "test",
        keybinding,
    }
    .requests()
}

#[test]
fn saving_keeps_the_projects_other_settings() {
    let mut config = json!({
        "environment": { "capabilities": { "projectSettingsOverrides": true } },
        "settings": { "projectSettingsOverrides": { "project-1": { "branchPrefix": "me/" } } },
        "keybindings": fixture()["keybindings"],
    });
    let scripts = list("scripts");
    let entry = json!({ "branchPrefix": "me/", "defaultProjectScripts": scripts });
    assert_eq!(
        requests(&config, &scripts, None, &[]),
        [(
            "server.updateSettings",
            json!({ "patch": { "projectSettingsOverrides": { "project-1": entry } } })
        )]
    );
    config["environment"] = json!({});
    assert_eq!(
        requests(&config, &scripts, Some("mod+shift+t"), &[]),
        [(
            "server.updateSettings",
            json!({ "patch": { "projectScriptOverrides": { "project-1": scripts } } })
        )]
    );
}

#[test]
fn a_shortcut_is_replaced_and_goes_away_with_its_last_script() {
    let config = json!({ "settings": {}, "keybindings": fixture()["keybindings"] });
    let scripts = list("scripts");
    let command = "script.test.run";
    let held = json!({ "key": "mod+shift+t", "command": command });
    let changed = requests(&config, &scripts, Some("mod+alt+t"), &[]);
    let expected = json!({ "key": "mod+alt+t", "command": command, "replace": held });
    assert_eq!(changed[1], ("server.upsertKeybinding", expected));
    let kept = &scripts[..2];
    let deleted = requests(&config, kept, Some(""), &[]);
    assert_eq!(deleted[1], ("server.removeKeybinding", held));
    let other = [("project-2".to_owned(), scripts.clone())];
    assert_eq!(requests(&config, kept, Some(""), &other).len(), 1);
}

/// A thread of a project with one script, on a server that keeps what it was asked.
mod shortcut {
    use std::pin::Pin;
    use std::sync::{Arc, Mutex};

    use core::prelude::v1::test;
    use gpui_kit::TestAppContext;
    use ortres_client::connection::{ConnectionStatus, RpcError, RpcStream};
    use ortres_client::store::{Row, ShellSnapshot, ShellState};
    use serde_json::{Value, json};

    use super::super::*;
    use crate::data::{Data, EnvironmentTransport, LOCAL_ENVIRONMENT};
    use crate::live::Live;
    use crate::shell::route::Route;
    use crate::theme::{Theme, apply_to_gpui_kit};

    type Reply<T> = Pin<Box<dyn Future<Output = Result<T, RpcError>> + Send>>;

    #[derive(Default)]
    struct Server(Mutex<Vec<(String, Value)>>);

    impl EnvironmentTransport for Server {
        fn status(&self) -> ConnectionStatus {
            ConnectionStatus::Connected
        }
        fn server_config(&self) -> Option<Arc<Value>> {
            let shortcut = json!({"key": "u", "modKey": true, "shiftKey": true});
            let binding = json!({"command": "script.test.run", "shortcut": shortcut});
            Some(Arc::new(json!({"settings": {}, "keybindings": [binding]})))
        }
        fn shell(&self) -> Option<Arc<ShellState>> {
            let script = json!({"id": "test", "name": "Test", "command": "npm test"});
            let project = json!({"id": "p", "workspaceRoot": "/work", "scripts": [script]});
            let thread = json!({"id": "t", "projectId": "p"});
            Some(Arc::new(ShellState {
                snapshot: Some(ShellSnapshot {
                    sequence: 1,
                    projects: Arc::new(vec![Row::from(project)]),
                    threads: Arc::new(vec![Row::from(thread)]),
                    older_settled: None,
                    removals: 0,
                }),
                ..ShellState::default()
            }))
        }
        fn call(&self, method: String, payload: Value) -> Reply<Value> {
            self.0.lock().unwrap().push((method, payload));
            Box::pin(async { Ok(Value::Null) })
        }
        fn subscribe(&self, _: String, _: Value) -> Reply<RpcStream> {
            Box::pin(std::future::pending())
        }
    }

    struct Empty;

    impl Render for Empty {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    #[gpui_kit::test]
    fn runs_the_script_in_the_open_thread(cx: &mut TestAppContext) {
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
        let tabs = cx.update(|cx| {
            let context = cx.new(|cx| ThreadContext::new(&Route::parse("/env/t"), cx));
            crate::screens::thread::terminal::shared(&context, cx)
        });
        let window = cx.add_window(|_, _| Empty);
        let keys = if cfg!(target_os = "macos") {
            "cmd-shift-u"
        } else {
            "ctrl-shift-u"
        };
        cx.simulate_keystrokes(window.into(), keys);
        for _ in 0..20 {
            cx.run_until_parked();
            runtime.block_on(tokio::task::yield_now());
        }
        let asked = server.0.lock().unwrap();
        let of = |method: &str| asked.iter().find(|call| call.0 == method);
        let open = &of("terminal.open").expect("no terminal was opened").1;
        let terminal = open["terminalId"].as_str().unwrap();
        assert!(terminal.starts_with("term-1-"), "{terminal}");
        assert_eq!(open["threadId"], "t");
        let write = &of("terminal.write").expect("nothing was typed").1;
        assert!(
            write["data"].as_str().unwrap().contains("npm test"),
            "{write}"
        );
        drop(tabs);
    }
}

/// The open dialog that adds a script, with `name` typed and focused, on a server that answers
/// the save with `answers`.
fn adding(answers: fn(&str, &Value) -> Option<Value>, cx: &mut TestAppContext) -> Desk {
    let desk = Desk::open(&[], answers, cx);
    let script = json!({"id": "check", "name": "Check", "command": "bun test"});
    desk.on(cx, |window, cx| {
        let route = Route::parse("/new?project=p");
        let context = cx.new(|cx| ThreadContext::new(&route, cx));
        let owner = cx.new(|cx| ScriptsRow::new(context, cx));
        editor::Editor::open(owner, None, Draft::of(&script, None), window, cx);
    });
    desk.settle(cx);
    desk
}

fn saves(desk: &Desk) -> usize {
    desk.sent("server.updateSettings").len() + desk.sent("projects.mutate").len()
}

#[gpui_kit::test]
fn enter_in_the_name_saves_the_script(cx: &mut TestAppContext) {
    let desk = adding(|_, _| Some(json!({})), cx);
    desk.press("enter", cx);
    assert_eq!(saves(&desk), 1);
    assert!(!desk.has_dialog(cx), "the saved dialog closes");
}

#[gpui_kit::test]
fn a_script_that_was_not_saved_stays_in_its_dialog(cx: &mut TestAppContext) {
    let desk = adding(|_, _| None, cx);
    desk.press("enter", cx);
    assert!(desk.has_dialog(cx), "Enter closed the dialog");
    assert_eq!(saves(&desk), 1);
    desk.press("enter", cx);
    assert_eq!(saves(&desk), 2, "the field still has the focus");
}
