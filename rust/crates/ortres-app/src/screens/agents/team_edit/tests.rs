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
    let (page, cx) =
        cx.add_window_view(|window, cx| CreateTeam::new(workspace, None, None, window, cx));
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
fn another_template_replaces_only_untouched_members(cx: &mut TestAppContext) {
    let (page, cx) = open(cx);
    cx.update(|window, cx| {
        window.click("team-template-build", cx);
        window.render_frame(cx);
    });
    let builder = page.update(cx, |page, cx| {
        assert_eq!(names(page, cx), ["Coordinator", "Builder", "Reviewer"]);
        assert_eq!(page.typed_name(cx), "Build team");
        page.members[1].key.clone()
    });
    cx.update(|window, cx| {
        page.update(cx, |page, cx| page.edit_member(&builder, window, cx));
        window.render_frame(cx);
        let dialog = page.read(cx).editing.as_ref().unwrap().1.clone();
        dialog.update(cx, |_, cx| cx.emit(Done(Some(json!({ "name": "Bea" })))));
    });
    cx.update(|window, cx| {
        window.render_frame(cx);
        window.click("team-template-review", cx);
        window.render_frame(cx);
    });
    page.read_with(cx, |page, cx| {
        assert_eq!(names(page, cx).last().map(String::as_str), Some("Bea"));
        assert_eq!(page.members.len(), 4);
        assert_eq!(page.typed_name(cx), "Review team");
        assert_eq!(page.manager_key(), Some(page.members[0].key.as_str()));
    });
}

#[gpui_kit::test]
fn a_team_is_made_with_its_manager_and_opens(cx: &mut TestAppContext) {
    let (page, cx) = open(cx);
    cx.update(|window, cx| {
        window.click("team-template-build", cx);
        window.render_frame(cx);
        window.click("team-create", cx);
        window.render_frame(cx);
    });
    page.read_with(cx, |page, cx| {
        let doc = page.workspace.read(cx).doc();
        let team = document::list(doc, "groups")
            .iter()
            .find(|group| text(group, "name") == "Build team")
            .unwrap();
        let members = document::members(doc, text(team, "id"));
        assert_eq!(members.len(), 3);
        let manager = document::agent(doc, text(team, "deputyId")).unwrap();
        assert_eq!(text(manager, "name"), "Coordinator");
        assert_eq!(text(manager, "role"), "Manager");
    });
}

#[gpui_kit::test]
fn escape_closes_the_member_dialog(cx: &mut TestAppContext) {
    let (page, cx) = open(cx);
    cx.update(|window, cx| {
        window.click("team-template-build", cx);
        window.render_frame(cx);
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
