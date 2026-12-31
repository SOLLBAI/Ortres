use core::prelude::v1::test;

use gpui_kit::test::TestWindowExt as _;

use super::*;

fn open(cx: &mut TestAppContext) -> (Entity<TeamSettings>, &mut VisualTestContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
    });
    let workspace = cx.new(|_| super::super::recorded_workspace());
    let (page, cx) =
        cx.add_window_view(|_, cx| TeamSettings::new(workspace, "team-shop".into(), cx));
    cx.simulate_resize(size(px(1200.), px(1400.)));
    (page, cx)
}

#[test]
fn the_team_comes_from_the_address() {
    assert_eq!(team_in("/agents/teams/t1/settings"), Some("t1"));
    assert_eq!(team_in("/agents/teams//settings"), None);
    assert_eq!(team_in("/agents/teams/t1/other"), None);
}

#[test]
fn a_save_writes_only_what_changed() {
    let recorded = super::super::recorded();
    let mut doc = recorded["workspace"].clone();
    let initial = manager_settings(document::group(&doc, "team-shop").unwrap());
    assert_eq!(initial["handoffLimit"], 6);
    let mut draft = initial.clone();
    draft["handoffLimit"] = json!(3);
    let changed = changed_settings(&draft, &initial);
    assert_eq!(changed, json!({ "handoffLimit": 3 }));

    // Another client changed the pace while the window was open.
    edits::update_group(&mut doc, "team-shop", &json!({ "replyDelaySeconds": 60 }));
    edits::update_agent(&mut doc, "leo", &json!({ "followsTeamAccess": true }));
    save_settings(&mut doc, "team-shop", &changed, Some("autonomous"));
    let group = document::group(&doc, "team-shop").unwrap();
    assert_eq!(group["replyDelaySeconds"], 60);
    assert_eq!(group["handoffLimit"], 3);
    let leo = document::agent(&doc, "leo").unwrap();
    assert_eq!(leo["executionMode"], "autonomous");
    assert_eq!(leo["followsTeamAccess"], false);
}

#[gpui_kit::test]
fn closing_with_changes_asks_first(cx: &mut TestAppContext) {
    let (page, cx) = open(cx);
    cx.update(|window, cx| {
        window.render_frame(cx);
        window.click("ask", cx);
    });
    cx.update(|window, cx| {
        window.render_frame(cx);
        window.click("team-settings-close", cx);
    });
    page.read_with(cx, |page, _| {
        assert!(page.confirm.is_some());
        let form = page.form.as_ref().unwrap();
        assert_eq!(form.changed()["requireApproval"], true);
    });
    cx.update(|window, cx| {
        window.render_frame(cx);
        window.click("agents-confirm-cancel", cx);
    });
    cx.update(|window, cx| {
        window.render_frame(cx);
        window.click("team-settings-save", cx);
    });
    page.read_with(cx, |page, cx| {
        let doc = page.workspace.read(cx).doc();
        let group = document::group(doc, "team-shop").unwrap();
        assert_eq!(group["decidePolicy"], "ask");
    });
}

#[gpui_kit::test]
fn escape_with_changes_asks_first(cx: &mut TestAppContext) {
    let (page, cx) = open(cx);
    cx.update(|window, cx| {
        window.render_frame(cx);
        window.click("ask", cx);
    });
    cx.update(|window, cx| window.render_frame(cx));
    cx.simulate_keystrokes("escape");
    page.read_with(cx, |page, _| assert!(page.confirm.is_some()));
}

#[gpui_kit::test]
fn every_section_draws(cx: &mut TestAppContext) {
    let (page, cx) = open(cx);
    cx.simulate_resize(size(px(900.), px(700.)));
    for section in Section::ALL {
        cx.update(|window, cx| {
            page.update(cx, |page, cx| page.pick(section, cx));
            window.render_frame(cx);
        });
    }
}
