use core::prelude::v1::test;

use super::*;

fn keys(config: Value) -> Vec<&'static str> {
    server_settings(&config).iter().map(|it| it.key).collect()
}

#[test]
fn skipped_runs_and_the_mac_setting_show_only_where_they_apply() {
    let few = keys(json!({ "settings": {}, "environment": {} }));
    assert!(!few.contains(&"workflowSkippedRunsKept"));
    assert!(!few.contains(&"fastWorktreeCheckout"));
    let recorded: Value = serde_json::from_str(include_str!("fixture.json")).unwrap_or_default();
    let all = keys(recorded["config"].clone());
    assert_eq!(all[2..4], ["workflowsEnabled", "workflowSkippedRunsKept"]);
    assert_eq!(all.last(), Some(&"fastWorktreeCheckout"));
}

#[gpui_kit::test]
fn the_page_draws_and_offers_the_number_of_skipped_runs(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
    });
    let (screen, window) = cx.add_window_view(LabsScreen::recorded);
    window.run_until_parked();
    let shown = screen.read_with(window, |screen, cx| {
        screen.form.value("workflowSkippedRunsKept", cx)
    });
    assert_eq!(shown, "200");
}
