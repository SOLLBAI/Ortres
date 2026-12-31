use core::prelude::v1::test;

use super::*;

fn open(cx: &mut TestAppContext, panel: Panel) -> (Entity<DiffsScreen>, &mut VisualTestContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
    });
    let (screen, window) =
        cx.add_window_view(move |window, cx| DiffsScreen::recorded(panel, window, cx));
    window.run_until_parked();
    (screen, window)
}

#[gpui_kit::test]
fn the_branch_prefix_is_a_field_and_shows_the_default(cx: &mut TestAppContext) {
    let (screen, window) = open(cx, Panel::Worktrees);
    screen.update(window, |screen, cx| {
        assert!(!screen.form.has("branchNamePrefix"));
        let config = json!({ "settings": { "branchNamingMode": "static" } });
        screen.recorded = Some(Stored {
            config: Some(Arc::new(config)),
            can_write: true,
            ..Stored::default()
        });
        cx.notify();
    });
    window.run_until_parked();
    let shown = screen.read_with(window, |screen, cx| {
        screen.form.value("branchNamePrefix", cx)
    });
    assert_eq!(shown, "ortres");
}

#[gpui_kit::test]
fn the_diffs_page_draws(cx: &mut TestAppContext) {
    let (screen, window) = open(cx, Panel::Diffs);
    assert!(screen.read_with(window, |screen, _| screen.notice.is_none()));
}
