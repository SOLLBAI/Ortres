use core::prelude::v1::test;

use gpui_kit::{AppContext as _, TestAppContext};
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
        conversations: &[],
        themes: &NO_THEMES,
        profiles: &[],
        settings: Default::default(),
        without_project: false,
        prompt_links: (None, None),
    }
}

static NO_THEMES: Themes = Themes {
    offered: Vec::new(),
    looks: [""; 4],
    look: 0,
};

fn listed<'a>(groups: &'a [Group], label: &str) -> Vec<&'a str> {
    let group = groups.iter().find(|group| group.label == label);
    let items = group.into_iter().flat_map(|group| &group.items);
    items.map(|item| item.value.as_str()).collect()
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
        Unfolded::default(),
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
                    "action:create-agent",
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
    let shown = groups(without, Page::Root, "", Unfolded::default());
    assert_eq!(
        values(&shown)[0].1,
        [
            "action:new-thread",
            "action:new-thread-in",
            "action:new-project",
            "action:add-project",
            "action:clone-project",
            "action:create-agent",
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
        Unfolded::default(),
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
        Unfolded::default(),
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
        Unfolded::default(),
    );
    assert_eq!(
        values(&shown),
        [(
            "Projects",
            vec![
                "new-thread-in:p-app",
                "new-thread-in:p-site",
                "action:new-thread-add-project",
            ]
        )]
    );
    assert_eq!(
        shown[0].items[1].run,
        Run::Navigate("/new?project=p-site".to_owned())
    );
}

#[test]
fn finds_a_setting_by_its_name_and_goes_to_its_row() {
    let (projects, threads) = recorded();
    let offered = Source {
        settings: crate::shell::settings_nav::model::Availability {
            environment: true,
            ..Default::default()
        },
        ..source(&projects, &threads, None)
    };
    let shown = groups(offered, Page::Root, "language", Unfolded::default());
    let settings = shown.iter().find(|group| group.label == "Settings");
    let first = settings.and_then(|group| group.items.first());
    assert!(first.is_some_and(|item| {
        matches!(&item.run, Run::Navigate(path) if path.starts_with("/settings/") && path.contains('#'))
            && item.description.as_deref().is_some_and(|it| it.starts_with("Settings · "))
    }));
}

#[test]
fn finds_teams_and_agents_and_folds_a_long_list() {
    let agents: Vec<Value> = (1..=7)
        .map(|index| {
            serde_json::json!({
                "id": format!("a{index}"), "name": format!("Tester {index}"), "role": "QA",
                "groupId": "team", "status": "idle", "color": "#5b8cff",
            })
        })
        .collect();
    let doc = serde_json::json!({
        "agents": agents,
        "groups": [{ "id": "team", "name": "Crew", "deputyId": "a1", "leaderId": "a1" }],
        "messages": { "a3": [{ "id": "m", "role": "user", "text": "hi", "at": "2026-12-30T10:00:00.000Z" }] },
        "tasks": [], "groupRequests": [],
    });
    let held = super::super::found::conversations(&[("p-app".to_owned(), doc)]);
    let (projects, threads) = recorded();
    let all = Source {
        conversations: &held,
        ..source(&projects, &threads, None)
    };
    let empty = groups(all, Page::Root, "", Unfolded::default());
    assert_eq!(listed(&empty, "Teams"), ["workspace-team:p-app:team"]);
    let agents = listed(&empty, "Agents");
    assert_eq!((agents.len(), agents[0]), (5, "workspace-agent:p-app:a3"));

    let found = groups(all, Page::Root, "tester", Unfolded::default());
    assert_eq!(listed(&found, "Agents").len(), 6);
    assert_eq!(
        listed(&found, "Agents").last(),
        Some(&"workspace-show-all:Agents")
    );
    let unfolded = Unfolded {
        conversations: true,
        ..Unfolded::default()
    };
    let found = groups(all, Page::Root, "tester", unfolded);
    assert_eq!(listed(&found, "Agents").len(), 7);
}

#[test]
fn a_project_opens_its_latest_thread() {
    let (projects, threads) = recorded();
    let shown = groups(
        source(&projects, &threads, None),
        Page::Root,
        "ortres",
        Unfolded::default(),
    );
    let project = shown.iter().find(|group| group.label == "Projects");
    let first = project.and_then(|group| group.items.first());
    assert!(first.is_some_and(|item| matches!(item.run, Run::OpenThread { .. })));
}

#[test]
fn offers_the_looks_as_one_row_each() {
    let (projects, threads) = recorded();
    let themes = Themes {
        looks: ["System", "Light", "Dark", "OLED"],
        look: 2,
        ..Themes::default()
    };
    let with_themes = Source {
        themes: &themes,
        ..source(&projects, &threads, None)
    };
    let list = groups(with_themes, Page::Appearance, "", Unfolded::default());
    let tails: Vec<_> = list[0]
        .items
        .iter()
        .map(|item| item.tail.is_some())
        .collect();
    assert_eq!(tails, [false, false, true, false]);
    let found = groups(
        with_themes,
        Page::Root,
        "change appearance oled",
        Unfolded::default(),
    );
    assert_eq!(listed(&found, "Suggestions"), ["appearance:OLED"]);
}

#[test]
fn a_list_without_the_word_searches_everything() {
    let (projects, threads) = recorded();
    let shown = groups(
        source(&projects, &threads, None),
        Page::NewThreadIn,
        "open settings",
        Unfolded::default(),
    );
    assert!(listed(&shown, "Actions").contains(&"action:settings"));
}

#[gpui_kit::test]
fn copies_the_highlighted_thread_link_or_the_open_thread(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::dark(), cx);
    });
    let mut held = None;
    let (_, cx) = cx.add_window_view(|window, cx| {
        let palette = cx.new(|cx| Palette::recorded(Theme::dark(), "", window, cx));
        held = Some(palette.clone());
        gpui_kit::component::Root::new(palette, window, cx)
    });
    let palette = held.unwrap();
    palette.update_in(cx, |palette, window, cx| {
        palette
            .input
            .update(cx, |input, cx| input.focus(window, cx));
    });
    cx.run_until_parked();

    let copy = if cfg!(target_os = "macos") {
        "cmd-shift-c"
    } else {
        "ctrl-shift-c"
    };
    cx.simulate_keystrokes(copy);
    assert_eq!(
        cx.update(|_, cx| cx.read_from_clipboard())
            .and_then(|item| item.text())
            .as_deref(),
        Some("https://app.t3.codes/threads/local/t-composer")
    );

    palette.update_in(cx, |palette, window, cx| {
        palette
            .input
            .update(cx, |input, cx| input.set_value("reconnect", window, cx));
    });
    cx.run_until_parked();
    palette.read_with(cx, |palette, _| {
        assert_eq!(
            palette
                .item(palette.highlighted)
                .map(|item| item.value.as_str()),
            Some("thread:t-ssh")
        );
    });
    cx.simulate_keystrokes(copy);
    assert_eq!(
        cx.update(|_, cx| cx.read_from_clipboard())
            .and_then(|item| item.text())
            .as_deref(),
        Some("https://app.t3.codes/threads/local/t-ssh")
    );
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
