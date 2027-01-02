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
fn an_agent_joins_with_the_access_of_the_team(cx: &mut TestAppContext) {
    let (panel, cx) = open(cx);
    cx.update(|window, cx| {
        panel.update(cx, |panel, cx| {
            panel.workspace.update(cx, |workspace, cx| {
                let mode = json!({ "defaultExecutionMode": "manual" });
                workspace.update_group(TEAM, mode, cx);
            });
            panel.open_add(window, cx);
            let View::Add(_, members) = &mut panel.view else {
                panic!("the picker is not open");
            };
            members.push(Entry {
                key: "docs".into(),
                copies: Some("docs".into()),
                settings: json!({}),
            });
        });
        window.render_frame(cx);
        window.click("add-members", cx);
    });
    panel.read_with(cx, |panel, cx| {
        let doc = panel.workspace.read(cx).doc();
        let members = document::members(doc, TEAM);
        let added = members.last().unwrap();
        assert_eq!(members.len(), 5);
        assert_eq!(added["executionMode"], "manual");
        assert_eq!(added["parentId"], "mia");
        assert!(matches!(panel.view, View::Main));
    });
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
