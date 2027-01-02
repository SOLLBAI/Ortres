use core::prelude::v1::test;

use gpui_kit::test::TestWindowExt as _;

use super::session::past_sessions;
use super::*;
use crate::screens::agents::recorded_workspace;

const TEAM: &str = "team-shop";

fn open(cx: &mut TestAppContext) -> (Entity<Overview>, &mut VisualTestContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
    });
    let workspace = cx.new(|_| recorded_workspace());
    let (panel, cx) = cx.add_window_view(|window, cx| {
        Overview::new(workspace, Conversation::Team(TEAM.into()), window, cx)
    });
    cx.simulate_resize(size(px(900.), px(1400.)));
    (panel, cx)
}

#[gpui_kit::test]
fn full_access_for_the_team_asks_first(cx: &mut TestAppContext) {
    let (panel, cx) = open(cx);
    let mode = |panel: &Overview, cx: &App| {
        let doc = panel.workspace.read(cx).doc();
        some_text(document::agent(doc, "leo").unwrap(), "executionMode").map(str::to_owned)
    };
    cx.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            let access = panel.access.clone();
            access.update(cx, |access, cx| access.pick("autonomous", window, cx));
        });
    });
    panel.read_with(cx, |panel, cx| {
        assert_ne!(mode(panel, cx).as_deref(), Some("autonomous"));
    });
    cx.update(|window, cx| {
        window.render_frame(cx);
        window.click("agents-confirm-action", cx);
    });
    panel.read_with(cx, |panel, cx| {
        assert_eq!(mode(panel, cx).as_deref(), Some("autonomous"));
    });
}

#[gpui_kit::test]
fn the_rules_have_a_way_back(cx: &mut TestAppContext) {
    let (panel, cx) = open(cx);
    cx.update(|window, cx| {
        window.render_frame(cx);
        window.click("open-rules", cx);
    });
    panel.read_with(cx, |panel, _| assert!(matches!(panel.view, View::Rules(_))));
    cx.update(|window, cx| {
        window.render_frame(cx);
        window.click("overview-back", cx);
    });
    panel.read_with(cx, |panel, _| assert!(matches!(panel.view, View::Main)));
}

#[test]
fn sums_usage_across_a_members_current_and_earlier_sessions() {
    let member = json!({
        "threadId": "current",
        "pastSessions": [
            { "threadId": "earlier", "endedAt": "2026-12-28T15:05:00.000Z" },
            { "threadId": "current" },
        ],
    });
    let threads = std::collections::HashMap::from([
        (
            "current",
            json!({
                "providerThreads": [{
                    "id": "pt-1",
                    "contextUsage": { "usedTokens": 20_000, "maxTokens": 100_000 }
                }],
                "activeProviderThreadId": "pt-1",
            }),
        ),
        (
            "earlier",
            json!({
                "providerTurns": [{
                    "id": "turn-1",
                    "tokenUsage": { "usedTokens": 40_000, "maxTokens": 100_000,
                        "updatedAt": "2026-12-28T15:00:00.000Z" }
                }],
            }),
        ),
    ]);
    let usage = usage::member_usage(&member, |id| threads.get(id)).unwrap();
    assert_eq!(usage.used_tokens, 60_000.);
    assert_eq!(usage.max_tokens, Some(200_000.));
    assert_eq!(usage.percent(), Some(30.));
}

#[test]
fn earlier_sessions_are_listed_from_the_newest() {
    let agent = json!({ "pastSessions": [
        { "threadId": "a", "endedAt": "2026-12-01T00:00:00.000Z" },
        { "threadId": "b", "endedAt": "2026-12-02T00:00:00.000Z" },
    ] });
    let ids: Vec<&str> = past_sessions(&agent)
        .into_iter()
        .map(|session| text(session, "threadId"))
        .collect();
    assert_eq!(ids, ["b", "a"]);
}

fn team_text(panel: &Entity<Overview>, key: &str, cx: &mut VisualTestContext) -> String {
    panel.read_with(cx, |panel, cx| {
        let doc = panel.workspace.read(cx).doc();
        text(document::group(doc, TEAM).unwrap(), key).to_owned()
    })
}

#[gpui_kit::test]
fn the_name_of_a_team_changes_in_place(cx: &mut TestAppContext) {
    let (panel, cx) = open(cx);
    let before = team_text(&panel, "name", cx);
    for (typed, key, shown, open) in [
        ("Harbour", "escape", before.as_str(), false),
        ("  ", "enter", before.as_str(), true),
        ("Harbour", "enter", "Harbour", false),
    ] {
        cx.update(|window, cx| {
            panel.update(cx, |panel, cx| {
                panel.rename(window, cx);
                panel.naming.as_ref().unwrap().follow(typed, window, cx);
            });
            window.render_frame(cx);
            window.press(key, cx);
        });
        assert_eq!(team_text(&panel, "name", cx), shown, "{typed} {key}");
        panel.read_with(cx, |panel, _| assert_eq!(panel.naming.is_some(), open));
    }
}

#[gpui_kit::test]
fn leaving_a_name_that_cannot_be_used_keeps_the_old_one(cx: &mut TestAppContext) {
    let (panel, cx) = open(cx);
    let before = team_text(&panel, "name", cx);
    cx.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.rename(window, cx);
            panel.naming.as_ref().unwrap().follow("", window, cx);
            panel.end_rename(true, cx);
            assert!(panel.naming.is_none());
        });
    });
    assert_eq!(team_text(&panel, "name", cx), before);
}

#[gpui_kit::test]
fn a_team_picture_can_be_removed_and_has_no_ready_made_icons(cx: &mut TestAppContext) {
    let (panel, cx) = open(cx);
    panel.update(cx, |panel, cx| {
        panel.change_team(json!({ "avatar": "🦊" }), cx)
    });
    cx.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("avatar-🦊").is_none());
    });
    // The two buttons show under the pointer only.
    let over = cx.update(|window, _| window.find("team-picture-change").bounds().center());
    cx.simulate_mouse_move(over, None, Modifiers::default());
    cx.update(|window, cx| {
        window.render_frame(cx);
        window.click("team-picture-remove", cx);
    });
    cx.run_until_parked();
    assert_eq!(team_text(&panel, "avatar", cx), "");
    cx.update(|window, cx| {
        window.render_frame(cx);
        assert!(window.try_find("team-picture-remove").is_none());
        window.click("team-picture-change", cx);
    });
    assert!(cx.did_prompt_for_paths());
}
