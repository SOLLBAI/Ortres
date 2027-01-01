use core::prelude::v1::test;

use gpui_kit::component::WindowExt as _;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{BorrowAppContext as _, TestAppContext};
use serde_json::{Value, json};

use super::model::*;
use super::{Start, clones, request, strings};
use crate::open_app_window;
use crate::ui::test_server::Desk;

fn recorded() -> Value {
    serde_json::from_str(include_str!("fixture.json")).unwrap_or(Value::Null)
}

#[test]
fn the_folder_field_starts_where_the_settings_say() {
    assert_eq!(initial_path(None), "~/");
    assert_eq!(initial_path(Some("  ")), "~/");
    assert_eq!(initial_path(Some("Desktop/dev")), "~/Desktop/dev/");
    assert_eq!(initial_path(Some("/srv/code")), "/srv/code/");
    assert_eq!(initial_path(Some("C:\\work")), "C:\\work\\");
}

#[test]
fn going_up_ends_at_the_root() {
    assert_eq!(
        parent_path("/home/dev/site/").as_deref(),
        Some("/home/dev/")
    );
    assert_eq!(parent_path("/home").as_deref(), Some("/"));
    assert_eq!(parent_path("/"), None);
    assert_eq!(parent_path("~/site").as_deref(), Some("~/"));
    assert_eq!(parent_path("~/"), None);
    assert_eq!(parent_path("C:\\work\\a").as_deref(), Some("C:\\work\\"));
}

#[test]
fn a_project_is_named_after_its_folder() {
    assert_eq!(project_title("/home/dev/website/"), "website");
    assert_eq!(project_title("C:\\work\\api"), "api");
    assert_eq!(project_title("~/notes"), "notes");
}

#[test]
fn windows_and_relative_paths_are_refused() {
    assert_eq!(
        resolve_path("C:\\work", false),
        Err(strings::WINDOWS_PATHS_ONLY)
    );
    assert_eq!(resolve_path("C:\\work", true), Ok("C:\\work".to_owned()));
    assert_eq!(
        resolve_path("./here", false),
        Err(strings::RELATIVE_NEEDS_PROJECT)
    );
    assert_eq!(
        resolve_path(" /srv/site/ ", false),
        Ok("/srv/site".to_owned())
    );
    assert!(same_folder("/srv/site/", "/srv/site"));
    assert!(!same_folder("", ""));
}

#[test]
fn a_clone_goes_into_a_folder_named_after_the_repository() {
    let url = "https://github.com/octo/website.git";
    assert_eq!(clone_destination("~/", url, None, false), "~/website");
    assert_eq!(
        clone_destination("~/", url, None, true),
        "~/github.com/octo/website"
    );
    assert_eq!(
        clone_destination("/srv", "git@example.test:octo/api.git", None, false),
        "/srv/api"
    );
    assert_eq!(destination_below("/srv/code/", "api"), "/srv/code/api");
    assert_eq!(destination_below("/srv/api/", "api"), "/srv/api/");
}

#[test]
fn a_short_name_is_read_as_a_repository_of_the_first_host() {
    assert_eq!(
        pasted_clone_url("octo/website"),
        "https://github.com/octo/website.git"
    );
    assert_eq!(
        pasted_clone_url("git@example.test:octo/api.git"),
        "git@example.test:octo/api.git"
    );
    assert!(is_incomplete_owner("github", "octo/"));
    assert!(!is_incomplete_owner("gitlab", "octo/"));
    assert!(!is_incomplete_owner("github", "octo/website"));
}

#[test]
fn a_web_page_is_read_as_its_repository() {
    for (page, repository) in [
        (
            "https://github.com/octo/website/blob/main/README.md?plain=1",
            "https://github.com/octo/website",
        ),
        (
            "https://gitlab.example.test/group/sub/project/-/tree/main",
            "https://gitlab.example.test/group/sub/project",
        ),
        (
            "https://codeberg.org/octo/website/src/branch/main",
            "https://codeberg.org/octo/website",
        ),
    ] {
        assert_eq!(pasted_clone_url(page), repository);
    }
    for kept in [
        "https://github.com/octo/website.git",
        "https://github.com/octo/website",
        "https://git.example.test/octo/website/src/branch/main",
    ] {
        assert_eq!(pasted_clone_url(kept), kept);
    }
}

#[test]
fn tab_completes_as_far_as_the_folders_agree() {
    let names = ["ortres", "ortres-web", "other"];
    assert_eq!(
        tab_completion(&names, "or"),
        Some(("ortres".to_owned(), false))
    );
    assert_eq!(
        tab_completion(&names, "oth"),
        Some(("other".to_owned(), true))
    );
    assert_eq!(tab_completion(&names, "o"), None);
    assert_eq!(tab_completion(&names, "x"), None);
}

#[test]
fn hosts_follow_the_settings_and_the_server() {
    let data = recorded();
    let settings = data.pointer("/config/settings");
    let discovery = data.get("discovery");
    let kinds: Vec<&str> = offered_hosts(settings, discovery)
        .iter()
        .map(|host| host.kind)
        .collect();
    assert_eq!(kinds, ["github", "gitlab"]);
    assert_eq!(source_hint(discovery, "github"), None);
    assert_eq!(
        source_hint(discovery, "gitlab").as_deref(),
        Some("Install the GitLab CLI (glab) and sign in.")
    );
    assert_eq!(
        source_hint(None, "github").as_deref(),
        Some(strings::PROVIDER_UNKNOWN)
    );
    let targets = publish_targets(settings, discovery);
    assert_eq!(targets.len(), 1);
    assert_eq!(targets[0].owner.as_deref(), Some("octo"));
    let by_default: Vec<&str> = offered_hosts(None, discovery)
        .iter()
        .map(|host| host.kind)
        .collect();
    assert_eq!(by_default, ["github"]);
}

#[test]
fn a_running_clone_says_how_far_it_is() {
    let clone = json!({
        "destinationPath": "/srv/website",
        "repository": null,
        "stage": "receiving",
        "percent": 40,
        "detail": "2 MiB/s",
    });
    assert_eq!(clones::name(&clone), "website");
    assert_eq!(
        clones::progress(&clone),
        "Receiving objects · 40% · 2 MiB/s"
    );
    let stalled = json!({ "stage": "receiving", "detail": "2 MiB/s", "stalled": true });
    assert_eq!(clones::progress(&stalled), "Receiving objects · Stalled");
}

#[gpui_kit::test]
fn the_dialog_opens_while_another_app_is_in_front(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let _opening = cx.update(open_app_window);
    cx.run_until_parked();
    let window = cx.update(|cx| cx.windows().into_iter().next());
    let window = window.expect("the window is open");
    gpui_kit::VisualTestContext::from_window(window, cx).deactivate_window();
    assert!(cx.update(|cx| cx.active_window().is_none()));

    cx.update(|cx| request(Start::Folder, cx));
    cx.run_until_parked();
    let is_open = window.update(cx, |_, window, cx| window.has_active_dialog(cx));
    assert!(is_open.expect("the window is still open"));
}

/// Folders for any path, and a source control answer with no hosts.
fn folders(method: &str, asked: &Value) -> Option<Value> {
    match method {
        "filesystem.browse" => {
            let path = asked["partialPath"].as_str().unwrap_or_default();
            Some(json!({
                "parentPath": path,
                "entries": [{"name": "site", "fullPath": format!("{path}site")}],
            }))
        }
        "server.discoverSourceControl" => Some(json!({})),
        _ => Some(json!({})),
    }
}

fn browsed(desk: &Desk) -> Vec<String> {
    let asked = desk.sent("filesystem.browse");
    let path = |it: &Value| it["partialPath"].as_str().unwrap_or_default().to_owned();
    asked.iter().map(path).collect()
}

#[gpui_kit::test]
fn enter_after_a_git_address_goes_on_to_the_folder(cx: &mut TestAppContext) {
    let desk = Desk::open(&[], folders, cx);
    cx.update(|cx| request(Start::Sources, cx));
    desk.settle(cx);
    // New project, a folder, then a Git URL.
    // The search leaves one source.
    desk.input("git url", cx);
    desk.press("enter", cx);
    desk.input("https://example.test/octo/website.git", cx);
    desk.press("enter", cx);

    assert!(desk.has_dialog(cx), "Enter closed the dialog");
    assert_eq!(browsed(&desk), ["~/"], "the folder step lists its parent");
    desk.press("enter", cx);
    assert_eq!(desk.sent("projectClone.start").len(), 1, "it clones");
}

#[gpui_kit::test]
fn enter_opens_the_marked_folder_and_the_dialog_stays(cx: &mut TestAppContext) {
    let desk = Desk::open(&[], folders, cx);
    cx.update(|cx| request(Start::Folder, cx));
    desk.settle(cx);
    desk.press("down", cx);
    desk.press("enter", cx);

    assert!(desk.has_dialog(cx), "Enter closed the dialog");
    assert_eq!(browsed(&desk).last().map(String::as_str), Some("~/site/"));
}

#[gpui_kit::test]
fn enter_picks_the_marked_machine(cx: &mut TestAppContext) {
    let desk = Desk::open(&["laptop"], folders, cx);
    cx.update(|cx| request(Start::Folder, cx));
    desk.settle(cx);
    let shown = |desk: &Desk, id: &'static str, cx: &mut TestAppContext| {
        desk.on(cx, |window, _| window.try_find(id).is_some())
    };
    desk.click("add-project-back", cx);
    assert!(
        shown(&desk, "add-project-sources", cx),
        "the machines are listed"
    );
    desk.press("down", cx);
    desk.press("enter", cx);

    assert!(desk.has_dialog(cx), "Enter closed the dialog");
    assert!(
        desk.on(cx, |window, _| window.try_find("add-project-add").is_some()),
        "the folder step is shown"
    );
}

#[gpui_kit::test]
fn a_project_is_added_on_the_machine_that_was_picked(cx: &mut TestAppContext) {
    let desk = Desk::open(&["laptop"], folders, cx);
    cx.update(|cx| request(Start::Machine, cx));
    desk.settle(cx);
    assert!(desk.sent("filesystem.browse").is_empty(), "no machine yet");
    // This computer comes first.
    desk.press("down", cx);
    desk.press("down", cx);
    desk.press("enter", cx);
    assert_eq!(
        desk.asked_of("filesystem.browse")
            .last()
            .map(String::as_str),
        Some("laptop")
    );
    desk.click("add-project-add", cx);
    assert_eq!(desk.asked_of("projects.mutate"), ["laptop"]);
}

#[gpui_kit::test]
fn a_host_that_cannot_be_reached_says_why(cx: &mut TestAppContext) {
    use crate::live::Live;
    use crate::live::ssh::Ssh;

    let home =
        std::env::temp_dir().join(format!("ortres-hosts-{}", crate::live::commands::new_id()));
    std::fs::create_dir_all(home.join(".ssh")).unwrap();
    std::fs::write(
        home.join(".ssh/config"),
        "Host box\n  HostName box.example.test\n",
    )
    .unwrap();
    let desk = Desk::open(&[], folders, cx);
    let ssh = Ssh::new(home.join("no-such-program"), home.clone(), None);
    cx.update(|cx| {
        cx.update_global::<Live, _>(|live, _| live.set_ssh(ssh));
        request(Start::Machine, cx);
    });
    desk.settle(cx);
    let shows = |id: gpui_kit::ElementId, cx: &mut TestAppContext| {
        desk.on(cx, |window, _| window.try_find(id).is_some())
    };
    assert!(!shows("add-project-ssh-error".into(), cx));
    // This computer is the first row, the host of the config the second.
    desk.click(("machine", 1_usize), cx);
    assert!(shows("add-project-ssh-error".into(), cx));
    assert!(shows(("machine", 1_usize).into(), cx));
    std::fs::remove_dir_all(home).unwrap();
}
