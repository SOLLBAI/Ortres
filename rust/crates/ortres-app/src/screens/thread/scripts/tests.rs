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
