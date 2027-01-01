use core::prelude::v1::test;

use gpui_kit::test::TestWindowExt as _;
use serde_json::json;

use super::*;

fn open(cx: &mut TestAppContext) -> (Entity<CreateTeam>, &mut VisualTestContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
    });
    let workspace = cx.new(|_| super::super::recorded_workspace());
    let (page, cx) = cx.add_window_view(|window, cx| {
        CreateTeam::new(workspace, Some("software-dev".into()), None, window, cx)
    });
    cx.simulate_resize(size(px(1000.), px(1400.)));
    cx.update(|window, cx| window.render_frame(cx));
    (page, cx)
}

fn names(page: &CreateTeam, cx: &App) -> Vec<String> {
    let doc = page.workspace.read(cx).doc();
    page.members
        .iter()
        .filter_map(|member| entry_values(doc, member))
        .map(|values| text(&values, "name").to_owned())
        .collect()
}

#[gpui_kit::test]
fn a_member_cannot_take_the_name_of_another(cx: &mut TestAppContext) {
    let (page, cx) = open(cx);
    let key = page.read_with(cx, |page, _| page.members[1].key.clone());
    cx.update(|window, cx| {
        page.update(cx, |page, cx| page.edit_member(&key, window, cx));
        window.render_frame(cx);
    });
    let mut typed = |name: &str| {
        cx.update(|window, cx| {
            let dialog = page.read(cx).editing.as_ref().unwrap().1.clone();
            dialog.update(cx, |dialog, cx| dialog.rename(name, cx));
            window.render_frame(cx);
        });
        cx.update(|window, cx| {
            window.render_frame(cx);
            window.click("member-save", cx);
        });
        page.read_with(cx, |page, cx| (page.editing.is_some(), names(page, cx)))
    };
    let (open, all) = typed("project manager");
    assert!(open);
    assert_eq!(all[1], "Backend");
    let (open, all) = typed("Bea");
    assert!(!open);
    assert_eq!(all[1], "Bea");
}

#[gpui_kit::test]
fn a_team_is_made_with_its_manager_and_opens(cx: &mut TestAppContext) {
    let (page, cx) = open(cx);
    cx.update(|window, cx| {
        window.click("team-create", cx);
        window.render_frame(cx);
    });
    page.read_with(cx, |page, cx| {
        let doc = page.workspace.read(cx).doc();
        let team = document::list(doc, "groups")
            .iter()
            .find(|group| text(group, "name") == "Software Dev Team")
            .unwrap();
        let members = document::members(doc, text(team, "id"));
        assert_eq!(members.len(), 5);
        let manager = document::agent(doc, text(team, "deputyId")).unwrap();
        assert_eq!(text(manager, "name"), "Project Manager");
        assert_eq!(text(manager, "role"), "Manager");
    });
}

#[gpui_kit::test]
fn escape_closes_the_member_dialog(cx: &mut TestAppContext) {
    let (page, cx) = open(cx);
    cx.update(|window, cx| {
        page.update(cx, |page, cx| {
            let key = page.members[0].key.clone();
            page.edit_member(&key, window, cx);
        });
        window.render_frame(cx);
        window.press("escape", cx);
        window.render_frame(cx);
    });
    page.read_with(cx, |page, _| assert!(page.editing.is_none()));
}
