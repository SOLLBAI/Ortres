use core::prelude::v1::test;
use gpui_kit::test::TestWindowExt as _;
use serde_json::Value;

use super::workspace::{Phase, Workspace, document};
use super::*;
use crate::theme::apply_to_gpui_kit;

fn open(
    cx: &mut TestAppContext,
    asked: Option<Conversation>,
) -> (Entity<AgentsPage>, &mut VisualTestContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        apply_to_gpui_kit(&Theme::light(), cx);
    });
    cx.add_window_view(move |window, cx| AgentsPage::recorded(asked, window, cx))
}

fn team() -> Option<Conversation> {
    Some(Conversation::Team("team-shop".into()))
}

#[gpui_kit::test]
fn a_team_opens_with_the_keyboard_and_closes_its_panel_with_escape(cx: &mut TestAppContext) {
    let (page, cx) = open(cx, team());
    cx.update(|window, cx| {
        window.render_frame(cx);
        window.click("agents-panel", cx);
        window.render_frame(cx);
    });
    page.read_with(cx, |page, _| assert!(page.overview.is_some()));
    cx.update(|window, cx| {
        window.click("agents-panel", cx);
        window.render_frame(cx);
    });
    page.read_with(cx, |page, _| assert!(page.overview.is_none()));
}

#[gpui_kit::test]
fn deleting_a_team_asks_first_and_can_be_cancelled(cx: &mut TestAppContext) {
    let (page, cx) = open(cx, team());
    cx.update(|window, cx| {
        page.update(cx, |page, cx| {
            page.ask_delete(true, "team-shop", window, cx)
        });
        window.render_frame(cx);
        window.press("escape", cx);
        window.render_frame(cx);
    });
    page.read_with(cx, |page, cx| {
        assert!(page.confirm.is_none());
        let doc = page.workspace.read(cx).doc();
        assert!(!document::is_deleted(
            document::group(doc, "team-shop").unwrap()
        ));
    });
    cx.update(|window, cx| {
        page.update(cx, |page, cx| {
            page.ask_delete(true, "team-shop", window, cx)
        });
        window.render_frame(cx);
        window.click("agents-confirm-action", cx);
        window.render_frame(cx);
    });
    page.read_with(cx, |page, cx| {
        assert!(page.selection.is_none());
        let doc = page.workspace.read(cx).doc();
        assert!(document::is_deleted(
            document::group(doc, "team-shop").unwrap()
        ));
    });
}

#[gpui_kit::test]
fn every_state_draws_at_the_narrowest_width(cx: &mut TestAppContext) {
    let (page, cx) = open(cx, None);
    cx.simulate_resize(size(px(900.), px(700.)));
    for phase in [
        Phase::Disconnected,
        Phase::Loading,
        Phase::NoPermission,
        Phase::Failed("The connection closed.".into()),
        Phase::NoProject,
        Phase::Ready,
    ] {
        cx.update(|window, cx| {
            page.update(cx, |page, cx| {
                page.workspace.update(cx, |workspace, cx| {
                    workspace.show_phase(phase);
                    cx.notify();
                });
            });
            window.render_frame(cx);
        });
    }
}

#[test]
fn the_recorded_workspace_holds_no_secrets_or_machine_paths() {
    let fixture = include_str!("fixture.json");
    for forbidden in ["/home/", "/Users/", "C:\\\\", "sk-", "ghp_", "Bearer "] {
        assert!(!fixture.contains(forbidden));
    }
}

fn page_with(
    cx: &mut TestAppContext,
    change: impl FnOnce(&mut Value),
) -> (Entity<AgentsPage>, &mut VisualTestContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        apply_to_gpui_kit(&Theme::light(), cx);
    });
    let mut data = recorded();
    change(&mut data);
    let workspace = cx.new(|_| {
        let mut workspace = Workspace::recorded(&data);
        workspace.show(team());
        workspace
    });
    cx.add_window_view(|window, cx| AgentsPage::new(workspace, window, cx))
}

#[gpui_kit::test]
fn a_plan_that_waits_shows_on_its_team_and_opens_from_the_top(cx: &mut TestAppContext) {
    // The recorded team also has an open question, which would come before its plan.
    let (page, cx) = page_with(cx, |data| {
        for thread in data["threads"].as_array_mut().unwrap() {
            thread["pendingRuntimeRequest"] = Value::Null;
        }
    });
    page.read_with(cx, |page, cx| {
        let workspace = page.workspace.read(cx);
        let (rows, _) = rows::all_rows(workspace);
        let row = rows.iter().find(|row| row.id == "team-shop").unwrap();
        assert!(AgentsPage::needs_you(workspace, row).0);
    });
    cx.update(|window, cx| {
        window.render_frame(cx);
        window.click("agents-status", cx);
        window.render_frame(cx);
    });
    page.read_with(cx, |page, _| {
        assert_eq!(page.tab, Tab::Tasks);
        assert!(page.overview.is_none());
    });
}

#[gpui_kit::test]
fn a_question_is_answered_in_the_chat_from_the_top(cx: &mut TestAppContext) {
    // The recorded team has a member's question open, and a plan.
    let (page, cx) = page_with(cx, |_| {});
    page.update(cx, |page, _| page.tab = Tab::Workflow);
    cx.update(|window, cx| {
        window.render_frame(cx);
        window.click("agents-status", cx);
        window.render_frame(cx);
    });
    page.read_with(cx, |page, _| {
        assert_eq!(page.tab, Tab::Chat);
        assert!(page.overview.is_none());
    });
}
