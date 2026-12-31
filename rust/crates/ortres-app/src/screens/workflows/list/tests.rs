use core::prelude::v1::test;

use gpui_kit::{AppContext as _, TestAppContext};

use super::*;
use crate::screens::workflows::run::recorded;

fn picks() -> Picks<'static> {
    Picks {
        tab: None,
        workflow: "",
        kind: EVERY_KIND,
        show_skipped: false,
        selected: None,
    }
}

fn ids(view: &View) -> Vec<&str> {
    view.listed
        .iter()
        .map(|it| it.run.run_id.as_str())
        .collect()
}

#[test]
fn the_list_opens_on_what_waits_and_shows_it() {
    let view = view(&recorded().snapshot, picks());
    assert_eq!(view.tab, Some(ListTab::NeedsYou));
    assert_eq!(ids(&view), ["run-release"]);
    assert_eq!(view.current.as_deref(), Some("run-release"));
    assert_eq!(view.kinds.len(), 1);
}

#[test]
fn a_run_opened_by_its_address_is_in_the_list_shown() {
    let view = view(
        &recorded().snapshot,
        Picks {
            selected: Some("run-old"),
            ..picks()
        },
    );
    assert_eq!(view.tab, Some(ListTab::All));
    assert_eq!(ids(&view), ["run-release", "run-checks", "run-old"]);
    assert_eq!(view.current.as_deref(), Some("run-old"));
}

#[test]
fn a_run_that_is_not_there_shows_no_other_one() {
    let view = view(
        &recorded().snapshot,
        Picks {
            selected: Some("run-gone"),
            ..picks()
        },
    );
    assert!(view.shown.is_none());
}

#[test]
fn a_file_is_followed_until_something_was_typed() {
    assert_eq!(disk_change("b", "a", false, None), DiskChange::Follow);
    assert_eq!(disk_change("b", "a", true, None), DiskChange::Stale);
    assert_eq!(disk_change("a", "a", true, None), DiskChange::Ignore);
    assert_eq!(disk_change("c", "a", true, Some("c")), DiskChange::Ignore);
    assert_eq!(disk_change("d", "a", true, Some("c")), DiskChange::Stale);
}

#[gpui_kit::test]
fn a_picked_run_closes_what_stood_beside_the_last_one(cx: &mut TestAppContext) {
    let theme = crate::theme::Theme::light();
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&theme, cx);
    });
    let page = cx.new(|cx| {
        let recorded = recorded();
        let mut page = WorkflowsPage::new(theme.clone(), cx);
        page.record(
            recorded.snapshot,
            Some("run-release"),
            recorded.detail,
            recorded.threads,
            recorded.now,
            cx,
        );
        page
    });
    page.update(cx, |page, cx| {
        page.toggle(
            PaneTab::Thread {
                thread: "thread-notes".to_owned(),
                env: None,
            },
            cx,
        );
        assert_eq!(page.pane.pane.len(), 1);
        page.select(Some("run-old".to_owned()), cx);
        assert_eq!(page.pane, PaneState::default());
        assert_eq!(page.feed.as_ref().map(|it| it.0.as_str()), Some("run-old"));
    });
}
