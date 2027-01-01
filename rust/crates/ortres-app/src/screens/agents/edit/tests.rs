use core::prelude::v1::test;

use gpui_kit::test::TestWindowExt as _;

use super::*;

fn open(
    cx: &mut TestAppContext,
    request: Request,
) -> (Entity<CreateAgent>, &mut VisualTestContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
    });
    let workspace = cx.new(|_| super::super::recorded_workspace());
    cx.add_window_view(|window, cx| CreateAgent::new(workspace, request, window, cx))
}

fn draft(page: &Entity<CreateAgent>, cx: &mut VisualTestContext) -> Value {
    page.read_with(cx, |page, cx| {
        page.fields.as_ref().unwrap().read(cx).values().clone()
    })
}

#[gpui_kit::test]
fn an_agent_needs_a_name_before_the_next_step(cx: &mut TestAppContext) {
    let (page, cx) = open(cx, Request::default());
    cx.update(|window, cx| {
        window.render_frame(cx);
        window.click("agent-next", cx);
        window.render_frame(cx);
    });
    page.read_with(cx, |page, _| {
        assert_eq!(page.step, Step::Basics);
        assert!(page.tried_next);
    });
    page.update(cx, |page, cx| {
        let fields = page.fields.clone().unwrap();
        fields.update(cx, |fields, cx| fields.change(json!({ "name": "Ada" }), cx));
    });
    cx.update(|window, cx| {
        window.render_frame(cx);
        window.click("agent-next", cx);
        window.render_frame(cx);
    });
    page.read_with(cx, |page, _| assert_eq!(page.step, Step::Model));
}

#[gpui_kit::test]
fn a_new_member_joins_its_team_under_the_manager(cx: &mut TestAppContext) {
    let request = Request {
        group: Some("team-shop".into()),
        ..Request::default()
    };
    let (page, cx) = open(cx, request);
    cx.update(|window, cx| window.render_frame(cx));
    let values = draft(&page, cx);
    let doc = page.read_with(cx, |page, cx| page.workspace.read(cx).doc().clone());
    let team = document::group(&doc, "team-shop").unwrap();
    let manager = some_text(team, "deputyId").or_else(|| some_text(team, "leaderId"));
    assert!(manager.is_some());
    assert_eq!(some_text(&values, "parentId"), manager);
}

#[gpui_kit::test]
fn every_step_draws_at_the_narrowest_width(cx: &mut TestAppContext) {
    let (page, cx) = open(cx, Request::default());
    cx.simulate_resize(size(px(600.), px(700.)));
    for step in Step::ALL {
        cx.update(|window, cx| {
            page.update(cx, |page, cx| {
                page.show(step);
                cx.notify();
            });
            window.render_frame(cx);
        });
    }
}

#[gpui_kit::test]
fn the_technical_fields_of_a_new_agent_are_folded(cx: &mut TestAppContext) {
    let (page, cx) = open(cx, Request::default());
    cx.simulate_resize(size(px(1000.), px(1400.)));
    cx.update(|window, cx| {
        page.update(cx, |page, cx| {
            page.show(Step::Model);
            cx.notify();
        });
        window.render_frame(cx);
    });
    let drawn = |cx: &mut VisualTestContext| {
        page.read_with(cx, |page, cx| {
            page.fields.as_ref().unwrap().read(cx).drew("harness")
        })
    };
    assert!(!drawn(cx));
    cx.update(|window, cx| window.click("new-agent-advanced-model", cx));
    cx.update(|window, cx| window.render_frame(cx));
    assert!(drawn(cx));
}

#[gpui_kit::test]
fn a_taken_name_stops_the_next_step(cx: &mut TestAppContext) {
    let (page, cx) = open(cx, Request::default());
    cx.update(|window, cx| window.render_frame(cx));
    for (name, step) in [("docs writer ", Step::Basics), ("Leo", Step::Model)] {
        page.update(cx, |page, cx| {
            let fields = page.fields.clone().unwrap();
            fields.update(cx, |fields, cx| fields.change(json!({ "name": name }), cx));
        });
        cx.update(|window, cx| {
            window.render_frame(cx);
            window.click("agent-next", cx);
            window.render_frame(cx);
        });
        page.read_with(cx, |page, _| assert_eq!(page.step, step, "{name}"));
    }
}
