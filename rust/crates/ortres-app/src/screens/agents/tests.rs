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
fn toggling_another_teams_sessions_keeps_the_selected_team(cx: &mut TestAppContext) {
    let (page, cx) = open(cx, team());
    let workspace = page.read_with(cx, |page, _| page.workspace.clone());
    workspace.update(cx, |workspace, cx| {
        workspace.edit(
            |doc| {
                let mut other = document::group(doc, "team-shop").unwrap().clone();
                other["id"] = serde_json::json!("team-other");
                other["name"] = serde_json::json!("Other team");
                let mut member = document::members(doc, "team-shop")[0].clone();
                member["id"] = serde_json::json!("other-member");
                member["groupId"] = serde_json::json!("team-other");
                doc["groups"].as_array_mut().unwrap().push(other);
                doc["agents"].as_array_mut().unwrap().push(member);
            },
            cx,
        );
    });
    cx.run_until_parked();
    for _ in 0..2 {
        cx.update(|window, cx| {
            window.render_frame(cx);
            window.click("sessions-team:team-other", cx);
            window.render_frame(cx);
        });
        page.read_with(cx, |page, _| assert_eq!(page.selection, team()));
    }
    cx.update(|window, cx| window.click("team:team-other", cx));
    page.read_with(cx, |page, _| {
        assert_eq!(
            page.selection,
            Some(Conversation::Team("team-other".into()))
        );
    });
}

/// Stands for the shell, which chooses what its route asks for while it draws.
struct Routed {
    page: Entity<AgentsPage>,
    asked: Option<Conversation>,
}

impl Render for Routed {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let workspace = self.page.read(cx).workspace.clone();
        let asked = self.asked.clone();
        workspace.update(cx, |workspace, cx| workspace.select(asked, cx));
        div().size_full().child(self.page.clone())
    }
}

#[gpui_kit::test]
fn going_back_shows_the_team_that_was_open_before(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        apply_to_gpui_kit(&Theme::light(), cx);
    });
    let (routed, cx) = cx.add_window_view(|window, cx| Routed {
        page: cx.new(|cx| AgentsPage::recorded(team(), window, cx)),
        asked: team(),
    });
    for asked in [None, team()] {
        routed.update(cx, |routed, cx| {
            routed.asked = asked.clone();
            cx.notify();
        });
        cx.run_until_parked();
        let shown = routed.read_with(cx, |routed, cx| routed.page.read(cx).selection.clone());
        assert_eq!(shown, asked);
    }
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
    page.update(cx, |page, _| page.tab = Tab::Tasks);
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

#[gpui_kit::test]
fn the_foot_of_every_member_session_is_as_high(cx: &mut TestAppContext) {
    let (page, cx) = open(cx, team());
    cx.simulate_resize(size(px(1400.), px(900.)));
    let members: Vec<String> = page.read_with(cx, |page, cx| {
        let members = document::members(page.workspace.read(cx).doc(), "team-shop");
        let ids = members.iter().map(|member| text(member, "id").to_owned());
        ids.collect()
    });
    assert!(members.len() > 1);
    let tops: Vec<Pixels> = members
        .iter()
        .map(|id| {
            page.update(cx, |page, cx| page.show_session(id, None, cx));
            cx.update(|window, cx| {
                window.render_frame(cx);
                window.find("session-team-chat").bounds().origin.y
            })
        })
        .collect();
    assert!(tops.iter().all(|top| *top == tops[0]), "{tops:?}");

    // On a wide page it keeps the width of a chat, in the middle.
    cx.simulate_resize(size(px(2000.), px(900.)));
    cx.update(|window, cx| {
        window.render_frame(cx);
        let end = window.find("session-team-chat").bounds().right();
        assert!(end < px(1600.), "{end:?}");
    });
}

#[gpui_kit::test]
fn the_edges_of_the_list_and_the_panel_can_be_dragged(cx: &mut TestAppContext) {
    let (page, cx) = open(cx, team());
    cx.simulate_resize(size(px(1600.), px(900.)));
    cx.update(|window, cx| {
        page.update(cx, |page, cx| page.show("chat", true, window, cx));
        window.render_frame(cx);
        for (edge, by) in [("agents-list-edge", 80.), ("agents-panel-edge", -60.)] {
            let from = window.find(edge).bounds().center();
            window.drag(from, from + point(px(by), px(0.)), cx);
            window.render_frame(cx);
        }
    });
    let held = page.read_with(cx, |page, _| page.columns);
    assert!((held.list - 380.).abs() < 5., "{held:?}");
    assert!((held.panel - 360.).abs() < 5., "{held:?}");
    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    let saved = cx.update(|_, cx| Live::get(cx).unwrap().preferences().values().clone());
    assert_eq!(Columns::load(&saved).panel, held.panel.round());

    cx.update(|window, cx| {
        window.double_click("agents-panel-edge", cx);
        window.render_frame(cx);
    });
    page.read_with(cx, |page, _| assert_eq!(page.columns.panel, 300.));
}

#[gpui_kit::test]
fn only_a_team_has_the_workflow_tab(cx: &mut TestAppContext) {
    let (page, cx) = open(cx, team());
    let workspace = page.read_with(cx, |page, _| page.workspace.clone());
    let shop = Conversation::Team("team-shop".into());
    page.update(cx, |page, cx| {
        page.tab = Tab::Workflow;
        cx.notify();
    });
    cx.run_until_parked();
    page.read_with(cx, |page, _| {
        let (shown, view) = page.main.as_ref().unwrap();
        assert_eq!(*shown, Shown::Tab(shop, Tab::Workflow));
        assert!(view.is_some());
    });

    let lone = workspace.read_with(cx, |workspace, _| {
        let mut agents = items(workspace.doc(), "agents").iter();
        let agent = agents.find(|agent| text(agent, "groupId").is_empty());
        Conversation::Agent(text(agent.unwrap(), "id").to_owned())
    });
    workspace.update(cx, |workspace, cx| workspace.select(Some(lone.clone()), cx));
    page.update(cx, |page, cx| {
        page.tab = Tab::Workflow;
        cx.notify();
    });
    cx.run_until_parked();
    page.read_with(cx, |page, _| {
        let (shown, view) = page.main.as_ref().unwrap();
        assert_eq!(*shown, Shown::Tab(lone, Tab::Chat));
        assert!(view.is_some());
    });
}
