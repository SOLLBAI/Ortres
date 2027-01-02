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

#[test]
fn the_settings_say_what_they_do_in_plain_words() {
    let shown = [
        s::ROUNDS,
        s::ROUNDS_HINT,
        s::WAKE_REPLY,
        s::WAKE_REPLY_HINT,
        s::WAKE_QUEUE,
        s::WAKE_QUEUE_HINT,
        s::OWN_WORKTREE,
        s::OWN_WORKTREE_HINT,
    ];
    for words in shown {
        let words = words.to_lowercase();
        for term in ["round", "wake", "worktree", "deputy", "hand-off", "token"] {
            assert!(!words.contains(term), "{term} in: {words}");
        }
    }
}

#[gpui_kit::test]
fn the_description_is_saved_by_itself(cx: &mut TestAppContext) {
    let (page, cx) = open(cx);
    for (typed, key, kept) in [
        ("Sells boats.", "enter", "Sells boats."),
        ("Sells cars.", "escape", "Sells boats."),
    ] {
        cx.update(|window, cx| {
            window.render_frame(cx);
            page.update(cx, |page, cx| {
                page.describe(window, cx);
                let block = page.describing.as_ref().unwrap();
                block.follow(typed, window, cx);
            });
            window.render_frame(cx);
            window.press(key, cx);
        });
        page.read_with(cx, |page, cx| {
            let doc = page.workspace.read(cx).doc();
            let group = document::group(doc, "team-shop").unwrap();
            assert_eq!(text(group, "description"), kept);
            assert!(page.describing.is_none());
            assert!(!page.unsaved(cx));
        });
    }
}
