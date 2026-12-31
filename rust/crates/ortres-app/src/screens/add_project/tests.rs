use std::future::Future as _;
use std::pin::pin;
use std::sync::Arc;
use std::task::{Context as C, Poll};

use gpui_kit::TestAppContext;
use gpui_kit::test::TestWindowExt as _;
use serde_json::{Value, json};

use core::prelude::v1::test;

use super::*;

fn ready<T: 'static>(task: Task<T>) -> T {
    let mut task = pin!(task);
    match task
        .as_mut()
        .poll(&mut C::from_waker(std::task::Waker::noop()))
    {
        Poll::Ready(out) => out,
        Poll::Pending => panic!("pending"),
    }
}

#[test]
fn clone_urls_follow_the_rust_rules() {
    assert_eq!(
        without_remote_url_credentials("https://user:secret@example.invalid/demo/app.git"),
        "https://example.invalid/demo/app.git"
    );
    assert_eq!(
        without_remote_url_credentials("git@example.invalid:demo/app.git"),
        "example.invalid:demo/app.git"
    );
    assert!(is_scp_like_clone_url("git@example.invalid:demo/app.git"));
    assert!(!is_scp_like_clone_url(
        "https://example.invalid/demo/app.git"
    ));
    assert_eq!(
        clone_url_protocol("git@example.invalid:demo/app.git"),
        Some(CloneProtocol::Ssh)
    );
    assert_eq!(
        clone_url_protocol("https://example.invalid/demo/app.git"),
        Some(CloneProtocol::Https)
    );
    assert_eq!(
        clone_url_repository_path("https://example.invalid/demo/app.git"),
        Some("app".into())
    );
    assert_eq!(
        clone_url_repository_path("git@example.invalid:demo/app.git"),
        Some("app".into())
    );
    assert_eq!(clone_url_repository_path("not a url"), None);
}

#[test]
fn model_browses_clones_and_checks_permissions() {
    let mut model = AddProjectModel::recorded();
    assert_eq!(model.view_state(), AddProjectViewState::NoMachine);
    model.select_environment("env-remote");
    assert_eq!(model.view_state(), AddProjectViewState::Disconnected);
    model.select_environment("env-local");
    assert_eq!(model.step, DialogStep::Folder);
    assert_eq!(model.view_state(), AddProjectViewState::Ready);
    assert_eq!(model.listing_entries.len(), 2);
    model.go_to_path("/work/alpha/src");
    model.browse_parent();
    assert_eq!(model.path, "/work/alpha");
    assert_eq!(model.clone_name(), Some("app".into()));
    assert_eq!(model.clone_destination(), Some("/work/app".into()));
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen_clone = Arc::clone(&seen);
    let on_command: OnProjectCommand = Arc::new(move |command| {
        seen_clone.lock().unwrap().push(command.clone());
        ActionOutcome::Success
    });
    assert_eq!(model.submit_project(&on_command), ActionOutcome::Success);
    assert_eq!(model.open_clone(), ());
    assert_eq!(model.submit_clone(&on_command), ActionOutcome::Success);
    assert_eq!(
        model.clone_toast.as_ref().unwrap().state,
        CloneToastState::Cloning
    );
    model.settle_clone(CloneToastState::Failed, Some("boom".into()));
    assert_eq!(
        model.clone_toast.as_ref().unwrap().state,
        CloneToastState::Failed
    );
    assert_eq!(model.cancel_clone(&on_command), ActionOutcome::Success);
    assert_eq!(seen.lock().unwrap().len(), 3);
    model.open_create();
    model.go_to_path("/work/new-folder");
    assert_eq!(model.submit_project(&on_command), ActionOutcome::Success);
    model.set_clone_url("bad");
    assert!(!model.clone_url_is_valid());
    assert_eq!(model.submit_clone(&on_command), ActionOutcome::Interrupted);
    assert!(model.form_error.is_some());
    model.ignored_search = "large".into();
    assert_eq!(model.visible_ignored_files().len(), 1);
    assert!(model.clone_toast.is_some());
}

#[test]
fn states_cover_loading_empty_failed_and_permissions() {
    let value: Value = serde_json::from_str(include_str!("fixture.json")).unwrap();
    let mut model = AddProjectModel::from_fixture(&value);
    model.select_environment("env-local");
    model.submitting = true;
    assert_eq!(model.view_state(), AddProjectViewState::Loading);
    model.submitting = false;
    model.listing_entries.clear();
    assert_eq!(model.view_state(), AddProjectViewState::Empty);
    model.form_error = Some("failed".into());
    assert_eq!(model.view_state(), AddProjectViewState::Failed);
    let mut fixture = value.clone();
    fixture["environments"][0]["canCreate"] = json!(false);
    let mut model = AddProjectModel::from_fixture(&fixture);
    model.select_environment("env-local");
    assert_eq!(model.view_state(), AddProjectViewState::NoPermission);
    let mut fixture = value.clone();
    fixture["environments"][0]["canBrowse"] = json!(false);
    let mut model = AddProjectModel::from_fixture(&fixture);
    model.select_environment("env-local");
    assert_eq!(model.view_state(), AddProjectViewState::BrowseNoPermission);
}

#[test]
fn fixture_has_no_secrets_or_machine_paths() {
    let fixture = include_str!("fixture.json");
    for forbidden in [
        "/home/",
        "/Users/",
        "C:\\\\",
        "sk-",
        "ghp_",
        "Bearer ",
        "~/.ortres",
    ] {
        assert!(!fixture.contains(forbidden));
    }
}

#[test]
fn copy_exists_in_web_sources() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let mut sources = String::new();
    for file in [
        "apps/web/src/components/AddProjectDialog.tsx",
        "apps/web/src/components/AddProjectToMachineDialog.tsx",
        "apps/web/src/components/CommandPaletteAddProject.tsx",
        "apps/web/src/components/ProjectCloneToastCoordinator.tsx",
    ] {
        sources.push_str(&std::fs::read_to_string(root.join(file)).unwrap_or_default());
    }
    let squash = |text: &str| text.split_whitespace().collect::<String>();
    let sources = squash(&sources).replace("<Var>", "").replace("</Var>", "");
    for text in [
        copy::ADD_PROJECT,
        copy::WHERE_IS_PROJECT,
        copy::ADD_PROJECT_ON,
        copy::PICK_FOLDER_CREATED,
        copy::CLONE_OR_CREATE,
        copy::CANCEL,
        copy::ADDING,
        copy::CONNECTING,
        copy::THIS_COMPUTER,
        copy::CANNOT_BROWSE,
        copy::LOADING,
        copy::NO_FOLDERS,
        copy::THE_NEW_MACHINE,
        copy::CLONE_TO_MACHINE,
        copy::CLONE_TO,
        copy::CHOOSE_FOLDER_OTHER,
        copy::CLONE_PROTOCOL,
        copy::COULD_NOT_START_CLONE,
        copy::NO_MACHINE,
        copy::THIS_MACHINE,
        copy::SEARCH_IGNORED,
        copy::NO_IGNORED_MATCH,
        copy::NO_IGNORED_COPY,
        copy::OVER_1MB,
        copy::FINDING_IGNORED,
        copy::STARTING,
        copy::CLONING,
        copy::CLONED,
        copy::FAILED_CLONE,
        copy::CANCELLED_CLONE,
        copy::FAILED_CANCEL,
        copy::FAILED_RETRY,
        copy::OPEN_PROJECT,
        copy::REMOVE_PROJECT,
        copy::RETRY,
        copy::CLONE_FAILED,
        copy::ERROR_OCCURRED,
        copy::NEW_PROJECT,
        copy::CREATES_PATH,
        copy::HOST_NEW_REPO,
    ] {
        assert!(sources.contains(&squash(text)), "missing copy: {text}");
    }
}

#[gpui_kit::test]
fn renders_light_dark_and_all_steps(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let mut models = vec![AddProjectModel::recorded()];
    let mut folder = AddProjectModel::recorded();
    folder.select_environment("env-local");
    models.push(folder);
    let mut clone = AddProjectModel::recorded();
    clone.select_environment("env-local");
    clone.open_clone();
    models.push(clone);
    let mut create = AddProjectModel::recorded();
    create.select_environment("env-local");
    create.open_create();
    models.push(create);
    let value: Value = serde_json::from_str(include_str!("fixture.json")).unwrap();
    let mut empty = value.clone();
    empty["environments"] = json!([]);
    models.push(AddProjectModel::from_fixture(&empty));
    for model in models {
        for theme in [Theme::light(), Theme::dark()] {
            let on_command: OnProjectCommand = Arc::new(|_| ActionOutcome::Success);
            let opening = cx.update(|cx| open_screen(cx, theme, model.clone(), on_command));
            cx.run_until_parked();
            let (window, _) = ready(opening).expect("window opens");
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window.remove_window();
            })
            .expect("renders");
            cx.run_until_parked();
        }
    }
    assert!(cx.update(|cx| cx.windows().is_empty()));
}
