use core::prelude::v1::test;
use gpui_kit::TestAppContext;
use gpui_kit::test::TestWindowExt as _;
use serde_json::json;

use super::*;

fn recorded() -> Value {
    serde_json::from_str(include_str!("fixture.json")).unwrap()
}

fn first() -> Project {
    let recorded = recorded();
    project(&recorded["projects"][0], &recorded["config"]["settings"])
}

#[test]
fn a_project_reads_its_row_and_its_overrides() {
    let project = first();
    assert_eq!(project.title, "Example Project");
    assert_eq!(project.workspace, "worktree");
    assert_eq!(project.model, None);
    assert!(!project.pinned && !project.archived);
    assert_eq!(
        project.folders,
        [("notes".into(), "/workspace/notes".into())]
    );
}

#[test]
fn a_default_is_an_override_where_the_server_has_them() {
    let config = recorded()["config"].clone();
    let (method, payload) =
        default_request(&config, "project-1", "defaultModelSelection", json!(null));
    assert_eq!(method, "server.updateSettings");
    assert_eq!(
        payload["patch"]["projectSettingsOverrides"]["project-1"],
        json!({ "defaultThreadEnvMode": "worktree", "defaultModelSelection": null })
    );
    let (method, payload) = default_request(
        &json!({}),
        "project-1",
        "defaultThreadEnvMode",
        json!("local"),
    );
    assert_eq!(method, "projects.mutate");
    assert_eq!(payload["type"], "project.update");
    assert_eq!(payload["defaultThreadEnvMode"], "local");
    assert!(payload["commandId"].is_string());
}

#[test]
fn removing_asks_with_the_threads_that_lists_show() {
    let recorded = recorded();
    let threads = list(&recorded, "threads");
    assert_eq!(thread_count(threads.iter(), "project-1"), 1);
    let (title, description) = removal_question(&first(), "This machine", 1);
    assert_eq!(
        title,
        "Remove project \"Example Project\" and delete its 1 thread?"
    );
    assert!(description.starts_with("Path: /workspace/example\nEnvironment: This machine\n"));
    assert_eq!(delete_request("project-1").1["force"], true);
}

#[test]
fn icons_folders_and_letters() {
    let mut project = first();
    assert!(has_default_icon(&project));
    assert_eq!(icon_words(&project), "Automatic");
    project.icon = json!({ "kind": "emoji", "emoji": "🚀" });
    assert!(!has_default_icon(&project));
    assert_eq!(icon_words(&project), "🚀");
    project.icon = default_icon(true);
    project.is_scratch = true;
    assert!(has_default_icon(&project));
    assert!(is_monogram("A1"));
    assert!(!is_monogram("") && !is_monogram("abc") && !is_monogram("a "));
    assert_eq!(tracked_folder_display_path("/a/b/c", "/a/b"), "c");
    assert_eq!(tracked_folder_display_path("/a/bc", "/a/b"), "/a/bc");
}

#[gpui_kit::test]
fn the_recorded_page_draws_light_and_dark(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    for theme in [crate::theme::Theme::light(), crate::theme::Theme::dark()] {
        cx.update(|cx| crate::theme::apply_to_gpui_kit(&theme, cx));
        let (_, window) = cx.add_window_view(|_, cx| ProjectsScreen::recorded(cx));
        window.run_until_parked();
        window.update(|window, cx| window.render_frame(cx));
    }
}
