use core::prelude::v1::test;

use gpui_kit::test::TestWindowExt as _;

use super::*;
use crate::screens::agents::recorded_workspace;

fn open<'a>(
    id: &str,
    cx: &'a mut TestAppContext,
) -> (Entity<MemberWindow>, &'a mut VisualTestContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
    });
    let workspace = cx.new(|_| recorded_workspace());
    let id = id.to_owned();
    let (page, cx) =
        cx.add_window_view(move |window, cx| MemberWindow::new(workspace, id, window, cx));
    cx.simulate_resize(size(px(1200.), px(900.)));
    (page, cx)
}

#[gpui_kit::test]
fn instructions_wait_for_save_and_other_fields_do_not(cx: &mut TestAppContext) {
    let (page, cx) = open("leo", cx);
    let saved = |page: &MemberWindow, cx: &App, key: &str| {
        let doc = page.workspace.read(cx).doc();
        document::agent(doc, "leo").unwrap()[key].clone()
    };
    cx.update(|_, cx| {
        page.update(cx, |page, cx| {
            page.change(&json!({ "role": "Payments" }), cx);
            page.change(&json!({ "instructions": "Write tests." }), cx);
        });
    });
    page.read_with(cx, |page, cx| {
        assert_eq!(saved(page, cx, "role"), "Payments");
        assert_ne!(saved(page, cx, "instructions"), "Write tests.");
    });
    cx.update(|window, cx| {
        window.render_frame(cx);
        window.click("member-done", cx);
    });
    page.read_with(cx, |page, _| assert!(page.confirm.is_some()));
    cx.update(|window, cx| {
        window.render_frame(cx);
        window.click("agents-confirm-cancel", cx);
    });
    cx.update(|window, cx| {
        window.render_frame(cx);
        window.click("member-save", cx);
    });
    page.read_with(cx, |page, cx| {
        assert_eq!(saved(page, cx, "instructions"), "Write tests.");
        assert_eq!(page.draft, page.saved);
    });
}

#[gpui_kit::test]
fn every_tab_draws(cx: &mut TestAppContext) {
    let (page, cx) = open("leo", cx);
    for width in [1200., 600.] {
        cx.simulate_resize(size(px(width), px(900.)));
        for tab in Tab::ALL {
            cx.update(|window, cx| {
                page.update(cx, |page, cx| {
                    for group in ["member-model", "member-tools", "member-advanced"] {
                        page.fields
                            .update(cx, |fields, cx| fields.unfold(group, true, cx));
                    }
                    page.show(tab, cx);
                });
                window.render_frame(cx);
            });
        }
    }
}

#[gpui_kit::test]
fn a_name_of_another_member_is_not_saved(cx: &mut TestAppContext) {
    let (page, cx) = open("leo", cx);
    let name = |page: &Entity<MemberWindow>, cx: &VisualTestContext| {
        page.read_with(cx, |page, cx| {
            let doc = page.workspace.read(cx).doc();
            text(document::agent(doc, "leo").unwrap(), "name").to_owned()
        })
    };
    let typed = |words: &str, cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            page.update(cx, |page, cx| {
                page.fields.clone().update(cx, |fields, cx| {
                    fields.change(json!({ "name": words }), cx);
                });
            });
            window.render_frame(cx);
        });
        cx.run_until_parked();
        cx.update(|window, cx| window.render_frame(cx));
    };
    typed(" ADA ", cx);
    assert_eq!(name(&page, cx), "Leo");
    page.read_with(cx, |page, _| {
        assert_eq!(page.name.as_deref(), Some(" ADA "))
    });
    // An agent of no team does not share the list.
    typed("Docs Writer", cx);
    assert_eq!(name(&page, cx), "Docs Writer");
    page.read_with(cx, |page, _| assert!(page.name.is_none()));
}
