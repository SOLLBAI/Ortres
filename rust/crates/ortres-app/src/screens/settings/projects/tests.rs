use std::future::Future as _;
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll};

use gpui_kit::TestAppContext;
use gpui_kit::test::TestWindowExt as _;
use serde_json::json;

use core::prelude::v1::test;

use super::*;

fn ready<T: 'static>(task: Task<T>) -> T {
    let mut task = std::pin::pin!(task);
    match task
        .as_mut()
        .poll(&mut TaskContext::from_waker(std::task::Waker::noop()))
    {
        Poll::Ready(output) => output,
        Poll::Pending => panic!("the task has not finished; run the executor first"),
    }
}

fn sink() -> (Arc<Mutex<Vec<Value>>>, OnMutation) {
    let sent = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&sent);
    let on_mutation: OnMutation = Arc::new(move |action| {
        sink.lock().unwrap().push(action.clone());
    });
    (sent, on_mutation)
}

#[test]
fn recorded_project_has_defaults_folders_and_actions() {
    let model = ProjectsModel::recorded();
    assert_eq!(model.state, LoadState::Ready);
    assert!(model.can_mutate());
    let project = model.project().unwrap();
    assert_eq!(project.title, "Example Project");
    assert_eq!(project.folders.len(), 2);
    assert_eq!(project.folders[0].state, "git");
    assert_eq!(project.actions.len(), 1);
    assert_eq!(project.default_environment, "automatic");
    assert_eq!(model.visible_folders().len(), 2);
    assert_eq!(model.visible_actions().len(), 1);
}

#[test]
fn rename_pin_archive_icon_and_folder_actions_update_the_project() {
    let mut model = ProjectsModel::recorded();
    let (sent, on_mutation) = sink();
    model.mutate(
        json!({ "type": "renameProject", "title": "New name" }),
        &on_mutation,
    );
    assert_eq!(model.project().unwrap().title, "New name");
    model.mutate(
        json!({ "type": "renameProject", "title": "  " }),
        &on_mutation,
    );
    assert_eq!(model.project().unwrap().title, "New name");
    model.mutate(json!({ "type": "togglePin" }), &on_mutation);
    assert!(model.project().unwrap().pinned);
    model.mutate(json!({ "type": "toggleArchive" }), &on_mutation);
    assert!(model.project().unwrap().archived);
    model.mutate(json!({ "type": "openIconPicker" }), &on_mutation);
    assert!(model.icon_picker_open);
    model.mutate(
        json!({ "type": "setIcon", "icon": { "kind": "lucide", "name": "rocket", "color": "red" } }),
        &on_mutation,
    );
    assert!(!model.icon_picker_open);
    assert_eq!(
        model.project().unwrap().project_icon.as_ref().unwrap().name,
        "rocket"
    );
    model.mutate(
        json!({ "type": "addFolder", "path": "/workspace/example/lib" }),
        &on_mutation,
    );
    assert_eq!(model.project().unwrap().folders.len(), 3);
    model.mutate(
        json!({ "type": "removeFolder", "path": "/workspace/example/lib" }),
        &on_mutation,
    );
    assert_eq!(model.project().unwrap().folders.len(), 2);
    model.mutate(
        json!({ "type": "addAction", "action": { "name": "Lint", "script": "vp lint" } }),
        &on_mutation,
    );
    assert_eq!(model.project().unwrap().actions.len(), 2);
    assert_eq!(sent.lock().unwrap().len(), 8);
}

#[test]
fn visible_rows_caps_long_folder_and_action_lists() {
    let mut model = ProjectsModel::recorded();
    model.visible_rows = 1;
    assert_eq!(model.visible_folders().len(), 1);
    assert_eq!(model.visible_actions().len(), 1);
    model.members[0].folders.clear();
    assert!(model.visible_folders().is_empty());
}

#[test]
fn logic_rules_match_the_web_file() {
    assert_eq!(SCRATCH_PROJECT_TITLE, "No project");
    assert!(!project_group_title_needs_update(
        &[("Same".to_owned(), true)],
        "Same",
        false
    ));
    assert!(project_group_title_needs_update(
        &[("Old".to_owned(), true)],
        "New",
        true
    ));
    assert!(project_group_title_needs_update(
        &[("New".to_owned(), false)],
        "New",
        true
    ));
    assert_eq!(default_project_icon(false), (None, None));
    let (_, icon) = default_project_icon(true);
    assert_eq!(icon.as_ref().unwrap().name, "message-square-dashed");
    assert!(has_default_project_icon(false, None, None));
    assert!(!has_default_project_icon(false, Some("icon.png"), None));
    assert!(has_default_project_icon(true, None, icon.as_ref()));
    assert_eq!(
        tracked_folder_display_path("/workspace/example/app", "/workspace/example"),
        "app"
    );
    assert_eq!(
        tracked_folder_display_path("/other/path", "/workspace/example"),
        "/other/path"
    );
}

#[test]
fn states_and_permissions_block_mutation() {
    for (fixture, state) in [
        (json!({ "connection": "loading" }), LoadState::Loading),
        (json!({ "connection": "failed" }), LoadState::Failed),
        (
            json!({ "connection": "disconnected" }),
            LoadState::Disconnected,
        ),
        (json!({ "canWriteAll": false }), LoadState::NoPermission),
    ] {
        let mut model = ProjectsModel::from_fixture(&fixture);
        assert_eq!(model.state, state);
        let (sent, on_mutation) = sink();
        model.mutate(json!({ "type": "togglePin" }), &on_mutation);
        assert!(sent.lock().unwrap().is_empty());
    }
    let empty = ProjectsModel::from_fixture(&json!({ "projects": [] }));
    assert!(empty.project().is_none());
    assert!(empty.visible_folders().is_empty());
}

#[test]
fn source_copy_exists_in_the_web_project_files() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let mut sources = String::new();
    for file in [
        "apps/web/src/components/settings/ProjectSettingsPanel.tsx",
        "apps/web/src/components/settings/ProjectDefaultsSettings.tsx",
        "apps/web/src/components/settings/ProjectRepositoriesSettings.tsx",
        "apps/web/src/components/settings/ProjectActionsSettings.tsx",
        "apps/web/src/components/settings/ProjectIconPickerDialog.tsx",
        "apps/web/src/components/settings/ProjectsSettings.tsx",
        "apps/web/src/components/settings/ProjectSettingsPanel.logic.ts",
        "apps/web/src/components/settings/ProjectDefaultsSettings.logic.ts",
        "apps/web/src/components/BranchToolbar.logic.ts",
    ] {
        sources.push_str(&std::fs::read_to_string(root.join(file)).unwrap_or_default());
    }
    let squash = |text: &str| text.split_whitespace().collect::<String>();
    let sources = squash(&sources);
    for text in [
        copy::PROJECT,
        copy::NAME,
        copy::NAME_DESCRIPTION,
        copy::PROJECT_NAME,
        copy::PROJECT_ICON,
        copy::RESET_ICON,
        copy::AUTOMATIC,
        copy::CHOOSE_ICON,
        copy::PIN,
        copy::PINNED_DESCRIPTION,
        copy::PIN_PROJECT,
        copy::ARCHIVE,
        copy::UNARCHIVE,
        copy::ARCHIVE_DESCRIPTION,
        copy::ARCHIVED_DESCRIPTION,
        copy::NEW_THREADS,
        copy::MODEL,
        copy::MODEL_DESCRIPTION,
        copy::WORKSPACE,
        copy::WORKSPACE_DESCRIPTION,
        copy::DEFAULT_WORKSPACE,
        copy::CURRENT_CHECKOUT,
        copy::NEW_WORKTREE,
        copy::ACTIONS,
        copy::ACTIONS_DESCRIPTION,
        copy::REPOSITORIES,
        copy::ADD_FOLDER,
        copy::TRACK_DESCRIPTION,
        copy::FOLDER_PATH,
        copy::FOLDER_PLACEHOLDER,
        copy::NO_FOLDERS,
        copy::GIT_REPOSITORY,
        copy::FOLDER,
        copy::MISSING,
        copy::REMOVE,
        copy::REMOVE_FROM_PROJECT,
        copy::CHECKOUTS,
        copy::CHOOSE_PROJECT_ICON,
        copy::CUSTOM_EMOJI,
        copy::EMOJI_PLACEHOLDER,
        copy::SAVE_ICON,
        copy::CANCEL,
        copy::NO_PROJECT,
        copy::PROJECT_UNAVAILABLE,
        copy::ADD_PROJECT,
        copy::SHARED_PERMISSION,
    ] {
        assert!(
            sources.contains(&squash(text)),
            "copy is not from the web app: {text}"
        );
    }
}

#[test]
fn the_workspace_is_picked_and_a_changed_icon_goes_back_to_automatic() {
    let mut model = ProjectsModel::recorded();
    let (sent, on_mutation) = sink();
    model.mutate(
        json!({ "type": "setWorkspace", "workspace": "local" }),
        &on_mutation,
    );
    assert_eq!(model.members[0].workspace, "local");
    model.mutate(
        json!({ "type": "setIcon", "icon": { "kind": "emoji", "name": "🚀" } }),
        &on_mutation,
    );
    assert_eq!(view::icon_words(&model.members[0]), "🚀");
    model.mutate(json!({ "type": "resetIcon" }), &on_mutation);
    assert_eq!(view::icon_words(&model.members[0]), copy::AUTOMATIC);
    assert_eq!(sent.lock().unwrap().len(), 3);
}

#[gpui_kit::test]
fn renders_projects_light_and_dark(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    for theme in [Theme::light(), Theme::dark()] {
        cx.update(|cx| crate::theme::apply_to_gpui_kit(&theme, cx));
        let model = ProjectsModel::recorded();
        let opening = cx.update(|cx| open_screen(cx, theme, model, Arc::new(|_| {})));
        cx.run_until_parked();
        let (window, _) = ready(opening).expect("the projects window opens");
        cx.update_window(window, |_, window, cx| {
            window.render_frame(cx);
            window.remove_window();
        })
        .expect("the projects screen draws");
        cx.run_until_parked();
    }
    assert!(cx.update(|cx| cx.windows().is_empty()));
}
