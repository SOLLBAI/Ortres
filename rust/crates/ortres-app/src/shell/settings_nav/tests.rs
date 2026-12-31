use core::prelude::v1::test;
use std::collections::BTreeSet;

use gpui_kit::*;
use serde_json::Value;

use super::model::{self, Availability, GROUPS};
use crate::shell::registry::{self, MenuPlacement};
use crate::ui::settings_target;

#[test]
fn the_sidebar_holds_the_entries_the_registry_lists() {
    let listed: BTreeSet<(&str, &str)> = registry::SCREENS
        .iter()
        .flat_map(|screen| screen.menus.iter())
        .filter(|entry| entry.placement == MenuPlacement::SettingsNav)
        .map(|entry| (entry.group.unwrap_or_default(), entry.label))
        .collect();
    let shown: BTreeSet<(&str, &str)> = GROUPS
        .iter()
        .flat_map(|group| {
            group.paths.iter().map(|path| {
                assert!(path.starts_with("/settings/"), "{path}");
                (group.heading, model::label(path).unwrap_or_default())
            })
        })
        .collect();
    assert_eq!(shown, listed);
}

#[test]
fn a_page_without_an_entry_lights_its_parent() {
    assert!(model::is_active(
        "/settings/diagnostics",
        "/settings/maintenance"
    ));
    assert!(model::is_active("/settings/chat", "/settings/chat"));
    assert!(!model::is_active("/settings/chat-more", "/settings/chat"));
}

#[test]
fn search_puts_the_named_setting_first_and_hides_what_is_not_offered() {
    let all = Availability {
        environment: true,
        secret_providers: false,
        fast_worktree_checkout: true,
        text_generators: true,
    };
    let found = model::search("default MODEL", all);
    assert_eq!(found[0].title, "Default model");
    assert_eq!(found[0].path, "/settings/threads");
    assert!(model::search("zzzz-no-such-setting", all).is_empty());
    assert!(
        model::search("secret", all)
            .iter()
            .all(|found| found.path != "/settings/secrets")
    );
}

/// The page of a settings path, as recorded.
fn page(path: &str, window: &mut Window, cx: &mut App) -> AnyView {
    use std::sync::Arc;

    use crate::screens::settings as pages;
    use crate::theme::Theme;

    macro_rules! model {
        ($module:ident, $screen:ident, $model:ident $(, $more:expr)+) => {{
            let model = pages::$module::$model::recorded();
            cx.new(|_| pages::$module::$screen::new(Theme::light(), model, $($more),+))
                .into()
        }};
    }
    macro_rules! view {
        ($module:ident, $screen:ident) => {
            cx.new(pages::$module::$screen::recorded).into()
        };
    }
    match path.trim_start_matches("/settings/") {
        "about" => model!(about, AboutScreen, AboutModel, Arc::new(|_| {})),
        "access" => view!(access, AccessScreen),
        "agent-profiles" => model!(
            agent_profiles,
            AgentProfilesScreen,
            AgentProfilesModel,
            Arc::new(|_| {})
        ),
        "appearance" => {
            let rows = cx.new(pages::appearance::AppearanceScreen::recorded);
            cx.new(|cx| pages::themes::ThemesScreen::recorded(cx).with_rows(rows))
                .into()
        }
        "archived" => view!(archived, ArchivedScreen),
        "browser" => model!(browser, BrowserScreen, BrowserModel, Arc::new(|_| {})),
        "chat" => cx
            .new(|cx| pages::chat::ChatScreen::recorded(pages::chat::Panel::Chat, window, cx))
            .into(),
        "threads" => cx
            .new(|cx| pages::chat::ChatScreen::recorded(pages::chat::Panel::Threads, window, cx))
            .into(),
        "connections" => view!(connections, ConnectionsScreen),
        "devices" => model!(devices, DevicesScreen, DevicesModel, Arc::new(|_| {})),
        "diagnostics" => model!(
            diagnostics,
            DiagnosticsScreen,
            DiagnosticsModel,
            Arc::new(|_| {})
        ),
        "diffs" => cx
            .new(|cx| pages::diffs::DiffsScreen::recorded(pages::diffs::Panel::Diffs, window, cx))
            .into(),
        "worktrees" => cx
            .new(|cx| {
                pages::diffs::DiffsScreen::recorded(pages::diffs::Panel::Worktrees, window, cx)
            })
            .into(),
        "general" => model!(general, GeneralScreen, GeneralModel, Arc::new(|_| {})),
        "inference" => model!(
            inference,
            InferenceScreen,
            InferenceModel,
            Arc::new(|_| {}),
            Arc::new(|_, _| {})
        ),
        "keybindings" => model!(
            keybindings,
            KeybindingsScreen,
            KeybindingsModel,
            Arc::new(|_| {})
        ),
        "labs" => cx
            .new(|cx| pages::labs::LabsScreen::recorded(window, cx))
            .into(),
        "maintenance" => model!(storage, StorageScreen, StorageModel, Arc::new(|_| {})),
        "projects" => view!(projects, ProjectsScreen),
        "providers" => cx
            .new(|_| pages::providers::ProvidersScreen::recorded(Theme::light()))
            .into(),
        "scheduled-tasks" => view!(scheduled_tasks, ScheduledTasksScreen),
        "secrets" => model!(secrets, SecretsScreen, SecretsModel, Arc::new(|_| {})),
        "skills" => view!(skills, SkillsScreen),
        "snap-shot" => model!(snap_shot, SnapShotScreen, SnapShotModel, Arc::new(|_| {})),
        "source-control" => cx
            .new(|cx| pages::source_control::SourceControlScreen::recorded(window, cx))
            .into(),
        "voice" => model!(voice, VoiceScreen, VoiceModel, Arc::new(|_| {})),
        other => panic!("no page for {other}"),
    }
}

struct Host(AnyView);

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.0.clone())
    }
}

/// Whether the page at `path` draws what a search for `target` leads to.
fn arrives(path: &str, target: &str, cx: &mut TestAppContext) -> bool {
    cx.update(|cx| settings_target::seek(target, model::title(target), cx));
    let (_, window) = cx.add_window_view(|window, cx| Host(page(path, window, cx)));
    window.run_until_parked();
    let found = window.update(|_, cx| settings_target::found(cx).is_some());
    window.update(|window, _| window.remove_window());
    window.run_until_parked();
    found
}

#[gpui_kit::test]
fn every_search_result_finds_its_row(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&crate::theme::Theme::light(), cx);
    });
    let entries: Vec<Value> = serde_json::from_str(include_str!("search.json")).unwrap_or_default();
    let mut missing = Vec::new();
    for entry in &entries {
        let id = entry["id"].as_str().unwrap_or_default();
        let path = entry["to"].as_str().unwrap_or_default();
        let target = entry["targetId"].as_str().unwrap_or(id);
        let left_out = model::NOT_BUILT.iter().any(|(held, _)| *held == id);
        if !left_out && !arrives(path, target, cx) {
            missing.push(id);
        }
    }
    let unexpected: Vec<_> = missing
        .iter()
        .filter(|id| !NOT_NATIVE.contains(id))
        .collect();
    assert!(unexpected.is_empty(), "no row on the page: {unexpected:?}");
}

/// Results the recorded pages do not show: rows behind the browser page's own "Advanced", and
/// rows only a connected app or a chosen setting brings.
const NOT_NATIVE: &[&str] = &[
    // Behind "Advanced".
    "browser-default-appearance",
    "browser-default-viewport",
    "browser-default-zoom",
    // Only with a connected app or a chosen setting.
    "keep-running-in-background",
    "linked-environments",
    "local-environment",
    "quit-confirmation",
    "speech-correction-word",
    "speech-post-processing-model",
];

#[gpui_kit::test]
fn a_result_on_the_open_page_is_marked_when_it_is_chosen(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&crate::theme::Theme::light(), cx);
    });
    let (_, window) = cx.add_window_view(|window, cx| Host(page("/settings/general", window, cx)));
    window.run_until_parked();
    let route = crate::shell::route::Route::parse("/settings/general#language");
    for _ in 0..2 {
        window.update(|window, cx| {
            super::lead_to(&route, cx);
            window.refresh();
        });
        window.run_until_parked();
        window.update(|_, cx| {
            assert_eq!(settings_target::found(cx).as_deref(), Some("row-language"))
        });
    }
}

#[test]
fn a_setting_without_a_row_is_not_a_search_result() {
    let all = Availability {
        environment: true,
        secret_providers: true,
        fast_worktree_checkout: true,
        text_generators: true,
    };
    for (id, _) in model::NOT_BUILT {
        let title = model::title(id).unwrap_or_default();
        assert!(!title.is_empty(), "{id} is not in search.json");
        let found = model::search(title, all);
        assert!(found.iter().all(|entry| entry.target != *id), "{id}");
    }
}
