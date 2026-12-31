use core::prelude::v1::test;

use gpui_kit::TestAppContext;
use ortres_client::store::Row;
use serde_json::Value;

use super::*;
use crate::shell::palette::Palette;
use crate::theme::Theme;

fn rows(recorded: &Value, name: &str) -> Vec<Row> {
    let rows = recorded.get(name).and_then(Value::as_array);
    rows.into_iter().flatten().cloned().map(Row::from).collect()
}

fn recorded() -> (Vec<Row>, Vec<Row>) {
    let recorded: Value = serde_json::from_str(include_str!("fixture.json")).unwrap_or_default();
    (rows(&recorded, "projects"), rows(&recorded, "threads"))
}

fn source<'a>(projects: &'a [Row], threads: &'a [Row], open: Option<&'a str>) -> Source<'a> {
    Source {
        projects,
        threads,
        environment_id: "local",
        open_thread: open,
        scratch_root: None,
        issues: true,
        workflows: false,
        thread_find: false,
        can_pin: true,
        now_ms: 1_798_675_200_000,
        sources: None,
    }
}

fn values(groups: &[Group]) -> Vec<(&str, Vec<&str>)> {
    groups
        .iter()
        .map(|group| {
            let items = group.items.iter().map(|item| item.value.as_str());
            (group.label, items.collect())
        })
        .collect()
}

#[test]
fn lists_the_first_actions_and_the_recent_threads() {
    let (projects, threads) = recorded();
    let shown = groups(
        source(&projects, &threads, Some("t-composer")),
        Page::Root,
        "",
        false,
    );
    assert_eq!(
        values(&shown),
        [
            (
                "Actions",
                vec![
                    "action:new-thread",
                    "action:new-thread-in",
                    "action:new-project",
                    "action:add-project",
                    "action:clone-project",
                    "action:parallel-worktrees",
                    "action:more-actions",
                ]
            ),
            (
                "Recent Threads",
                vec!["thread:t-ssh", "thread:t-docs", "thread:t-perf"]
            ),
        ]
    );
}

#[test]
fn offers_only_what_the_page_and_the_server_allow() {
    let (projects, threads) = recorded();
    let without = Source {
        issues: false,
        can_pin: false,
        ..source(&projects, &threads, None)
    };
    let shown = groups(without, Page::Root, "", false);
    assert_eq!(
        values(&shown)[0].1,
        [
            "action:new-thread",
            "action:new-thread-in",
            "action:new-project",
            "action:add-project",
            "action:clone-project",
            "action:open-file-picker",
            "action:more-actions",
        ]
    );
}

#[test]
fn a_leading_angle_bracket_searches_actions_only() {
    let (projects, threads) = recorded();
    let shown = groups(
        source(&projects, &threads, None),
        Page::Root,
        "> settings",
        false,
    );
    let mut found = values(&shown);
    found.iter_mut().for_each(|group| group.1.sort_unstable());
    assert_eq!(
        found,
        [(
            "Actions",
            vec!["action:project-settings", "action:settings"]
        )]
    );
}

#[test]
fn finds_threads_and_keeps_the_open_one_last() {
    let (projects, threads) = recorded();
    let shown = groups(
        source(&projects, &threads, Some("t-composer")),
        Page::Root,
        "ortres",
        false,
    );
    let listed = values(&shown);
    let threads = listed.iter().find(|group| group.0 == "Threads");
    assert_eq!(
        threads.and_then(|group| group.1.last().copied()),
        Some("thread:t-composer")
    );
}

#[test]
fn lists_every_project_for_a_new_thread() {
    let (projects, threads) = recorded();
    let shown = groups(
        source(&projects, &threads, None),
        Page::NewThreadIn,
        "",
        false,
    );
    assert_eq!(
        values(&shown),
        [(
            "Projects",
            vec!["new-thread-in:p-app", "new-thread-in:p-site"]
        )]
    );
    assert_eq!(
        shown[0].items[1].run,
        Run::Navigate("/new?project=p-site".to_owned())
    );
}

#[test]
fn offers_a_thread_without_a_project_where_the_server_has_a_folder_for_one() {
    let mut without = source(&[], &[], None);
    without.scratch_root = Some("/work/none");
    let shown = groups(without, Page::NewThreadIn, "", false);
    assert_eq!(
        values(&shown),
        [("Projects", vec!["new-thread-in:no-project"])]
    );
    assert_eq!(shown[0].items[0].run, Run::StartScratch);
}

#[gpui_kit::test]
fn moves_with_the_keyboard_and_opens_the_next_page(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::dark(), cx);
    });
    let (palette, cx) =
        cx.add_window_view(|window, cx| Palette::recorded(Theme::dark(), "", window, cx));
    palette.update_in(cx, |palette, window, cx| {
        palette
            .input
            .update(cx, |input, cx| input.focus(window, cx));
    });
    cx.run_until_parked();

    cx.simulate_keystrokes("up");
    palette.read_with(cx, |palette, _| {
        assert_eq!(palette.highlighted + 1, palette.count());
    });
    cx.simulate_keystrokes("down down enter");
    palette.read_with(cx, |palette, _| {
        assert_eq!(palette.page, Page::NewThreadIn);
        assert_eq!(palette.highlighted, 0);
    });
    cx.simulate_keystrokes("backspace");
    palette.read_with(cx, |palette, _| assert_eq!(palette.page, Page::Root));
}
