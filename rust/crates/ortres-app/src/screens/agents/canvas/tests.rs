use core::prelude::v1::test;

use gpui_kit::test::TestWindowExt as _;
use serde_json::json;

use super::super::recorded;
use super::super::workspace::document;
use super::designer::Designer;
use super::*;

const TEAM: &str = "team-shop";

/// The recorded team while nobody works, in a window with its designer open.
fn open(cx: &mut TestAppContext) -> (Entity<Workspace>, Entity<Designer>, &mut VisualTestContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
    });
    let mut data = recorded();
    let doc = &mut data["workspace"];
    for agent in doc["agents"].as_array_mut().unwrap() {
        agent["status"] = json!("idle");
    }
    doc["tasks"] = json!([]);
    doc["groupRequests"] = json!([]);
    let workspace = cx.new(|_| Workspace::recorded(&data));
    let shown = workspace.clone();
    let (designer, cx) =
        cx.add_window_view(|window, cx| Designer::new(shown, TEAM.to_owned(), window, cx));
    cx.simulate_resize(size(px(1280.), px(900.)));
    for _ in 0..3 {
        cx.update(|window, cx| window.render_frame(cx));
    }
    (workspace, designer, cx)
}

fn links(workspace: &Entity<Workspace>, cx: &VisualTestContext) -> usize {
    cx.read(|cx| document::list(workspace.read(cx).doc(), "edges").len())
}

#[gpui_kit::test]
fn a_card_moves_where_it_is_dragged(cx: &mut TestAppContext) {
    let (workspace, _, cx) = open(cx);
    let place = |cx: &VisualTestContext| {
        cx.read(|cx| {
            let agent = document::agent(workspace.read(cx).doc(), "leo").unwrap();
            (agent["x"].clone(), agent["y"].clone())
        })
    };
    let before = place(cx);
    let from = cx.update(|window, _| window.find("node-leo").bounds().center());
    let to = from + point(px(40.), px(30.));
    cx.simulate_mouse_down(from, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
    cx.simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
    assert_ne!(place(cx), before);
}

#[gpui_kit::test]
fn a_link_is_removed_and_cancel_brings_it_back(cx: &mut TestAppContext) {
    let (workspace, designer, cx) = open(cx);
    let before = links(&workspace, cx);
    designer.update_in(cx, |designer, _, cx| {
        designer.board().update(cx, |board, cx| {
            board.select("leo", false, cx);
            board.unlink_selected(cx);
        });
    });
    assert!(links(&workspace, cx) < before);
    cx.update(|window, cx| {
        window.render_frame(cx);
        window.click("designer-cancel", cx);
    });
    cx.update(|window, cx| {
        window.render_frame(cx);
        window.click("agents-confirm-action", cx);
    });
    assert_eq!(links(&workspace, cx), before);
}

#[gpui_kit::test]
fn an_unchanged_workflow_closes_without_a_question(cx: &mut TestAppContext) {
    let (_, designer, cx) = open(cx);
    let closed = std::rc::Rc::new(std::cell::Cell::new(false));
    let seen = closed.clone();
    cx.update(|_, cx| {
        cx.subscribe(&designer, move |_, _: &designer::Closed, _| seen.set(true))
            .detach();
    });
    cx.update(|window, cx| window.click("designer-cancel", cx));
    assert!(closed.get());
}

#[gpui_kit::test]
fn a_working_team_only_shows_its_workflow(cx: &mut TestAppContext) {
    let (workspace, designer, cx) = open(cx);
    cx.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.update_agent("leo", json!({ "status": "running" }), cx);
        });
        window.render_frame(cx);
        designer.update(cx, |designer, cx| {
            designer
                .board()
                .update(cx, |board, cx| board.select_only(Some("leo".into()), cx));
        });
        window.render_frame(cx);
        assert!(window.try_find("node-leo").is_some());
        assert!(window.try_find("designer-name").is_none());
    });
}
