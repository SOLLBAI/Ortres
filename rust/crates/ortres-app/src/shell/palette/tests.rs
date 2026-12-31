use core::prelude::v1::test;

use super::*;

#[derive(Default)]
struct Calls {
    log: Vec<Callback>,
}

impl Callbacks for Calls {
    fn dispatch(&mut self, callback: Callback) {
        self.log.push(callback);
    }
}

#[test]
fn ui_reducer_opens_tracks_session_and_restores_child_search() {
    let mut state = UiState::default();
    state = reduce_ui_state(&state, UiAction::OpenSearch("abc".into()));
    assert!(state.open);
    assert_eq!(state.session, 1);
    assert_eq!(state.mode, Mode::Command);
    assert_eq!(
        state.open_intent,
        Some(OpenIntent::Search {
            query: "abc".into()
        })
    );
    let child = reduce_ui_state(
        &state,
        UiAction::OpenChildSearch {
            mode: Mode::Files,
            context: ReturnContext {
                query: "abc".into(),
            },
        },
    );
    assert_eq!(child.mode, Mode::Files);
    assert_eq!(child.session, 1);
    let back = reduce_ui_state(&child, UiAction::BackToCommand);
    assert_eq!(back.mode, Mode::Command);
    assert_eq!(
        back.restored_search,
        Some(ReturnContext {
            query: "abc".into()
        })
    );
    let closed = reduce_ui_state(&state, UiAction::SetOpen(false));
    assert!(!closed.open);
    assert!(closed.open_intent.is_none());
    let toggled = reduce_ui_state(&state, UiAction::ToggleMode(Mode::Command));
    assert!(!toggled.open);
    let files = reduce_ui_state(&state, UiAction::ToggleMode(Mode::Files));
    assert!(files.open);
    assert_eq!(files.mode, Mode::Files);
}

#[test]
fn search_stack_pushes_backs_and_resets() {
    let mut state = SearchState::default();
    reduce_search_query(&mut state, "root".into());
    reduce_search_push(
        &mut state,
        SearchView {
            initial_query: Some("file".into()),
        },
    );
    assert_eq!(state.query, "file");
    reduce_search_push(
        &mut state,
        SearchView {
            initial_query: None,
        },
    );
    assert_eq!(state.query, "");
    reduce_search_back(&mut state);
    assert_eq!(state.query, "file");
    assert_eq!(state.views.len(), 1);
    reduce_search_back(&mut state);
    assert_eq!(state.query, "root");
    assert!(state.views.is_empty());
    reduce_search_push(
        &mut state,
        SearchView {
            initial_query: Some("x".into()),
        },
    );
    reduce_search_reset(&mut state, "reset".into());
    assert_eq!(state.query, "reset");
    assert!(state.views.is_empty());
}

#[test]
fn rows_skip_disabled_items_and_keep_item_indices() {
    let groups = vec![(
        "actions".into(),
        "Actions".into(),
        vec![
            PaletteItem {
                value: "a".into(),
                title: "A".into(),
                ..PaletteItem::default()
            },
            PaletteItem {
                value: "b".into(),
                title: "B".into(),
                disabled: true,
                ..PaletteItem::default()
            },
            PaletteItem {
                value: "c".into(),
                title: "C".into(),
                ..PaletteItem::default()
            },
        ],
    )];
    let built = build_rows(&groups);
    assert_eq!(built.item_values, vec!["a", "c"]);
    assert_eq!(built.row_index_by_item_index, vec![1, 3]);
    assert_eq!(
        built.rows[0],
        Row::Label {
            key: "group:actions".into(),
            label: "Actions".into(),
            first: true
        }
    );
    assert_eq!(find_highlighted(&groups, Some("b")), None);
    assert_eq!(find_highlighted(&groups, Some("c")).unwrap().title, "C");
}

#[test]
fn add_project_entry_and_mode() {
    assert_eq!(add_project_entry(&[], Some("e")), "connect-environment");
    assert_eq!(add_project_entry(&["e".into()], None), "choose-environment");
    assert_eq!(
        add_project_entry(&["e1".into(), "e2".into()], Some("e1")),
        "choose-environment"
    );
    assert_eq!(add_project_entry(&["e".into()], Some("e")), "choose-source");
    assert_eq!(get_mode(true, false), "root");
    assert_eq!(get_mode(true, true), "root-browse");
    assert_eq!(get_mode(false, false), "submenu");
    assert_eq!(get_mode(false, true), "submenu-browse");
}

#[test]
fn browse_filters_hidden_and_appends_paths() {
    let entries = load_fixture().browse.entries;
    assert_eq!(filter_browse(&entries, "", false).len(), 2);
    assert_eq!(filter_browse(&entries, "", true).len(), 3);
    assert_eq!(filter_browse(&entries, "read", true)[0].name, "README.md");
    assert_eq!(
        append_browse_path("/work/example/", "src"),
        "/work/example/src"
    );
    assert_eq!(append_browse_path("/", "home"), "/home");
    let mut screen = Screen::new(load_fixture());
    let mut calls = Calls::default();
    screen.descend_browse("src", &mut calls);
    assert_eq!(screen.fixture.browse.path, "/work/example/src");
    assert_eq!(
        calls.log,
        vec![Callback::LoadBrowse("/work/example/src".into())]
    );
}

#[test]
fn grouped_filtering_and_empty_copy() {
    let mut screen = Screen::new(load_fixture());
    let groups = screen.root_groups();
    assert_eq!(groups[0].1, "Actions");
    assert!(groups.iter().any(|(key, _, _)| key == "threads"));
    assert_eq!(screen.rows().item_values.len(), 6);
    screen.set_query("login".into());
    assert_eq!(screen.rows().item_values, vec!["thread:env-1:thread-1"]);
    screen.set_query("no such thing".into());
    assert_eq!(screen.empty_copy(), Some(strings::NO_MATCHING_COMMANDS));
    screen.apply(UiAction::OpenChildSearch {
        mode: Mode::Files,
        context: ReturnContext::default(),
    });
    assert_eq!(screen.empty_copy(), Some(strings::NO_MATCHING_ACTIONS));
    assert_eq!(screen.placeholder(), strings::SEARCH_FILES_PLACEHOLDER);
}

#[test]
fn highlight_wraps_and_activation_dispatches_callbacks() {
    let mut screen = Screen::new(load_fixture());
    let mut calls = Calls::default();
    screen.open_search("");
    assert!(screen.highlighted_item().is_none());
    screen.highlight_next(1);
    assert_eq!(screen.highlighted.as_deref(), Some("command:new-thread"));
    screen.highlight_next(-1);
    assert_eq!(screen.highlighted.as_deref(), Some("thread:env-1:thread-2"));
    screen.highlight_next(1);
    screen.activate_highlighted(&mut calls);
    assert_eq!(calls.log, vec![Callback::Run("new-thread".into())]);
    assert!(!screen.is_open());
    screen.open_search("");
    screen.activate("theme:dark", &mut calls);
    assert_eq!(screen.fixture.selected_theme, "dark");
    assert!(matches!(calls.log.last(), Some(Callback::ChangeTheme(t)) if t == "dark"));
}

#[test]
fn theme_items_are_all_present_with_labels() {
    let items = theme_items("oled");
    assert_eq!(
        items.iter().map(|i| i.title.as_str()).collect::<Vec<_>>(),
        vec!["System", "Light", "Dark", "OLED"]
    );
    assert_eq!(items[3].value, "theme:oled");
    let screen = Screen::new(load_fixture());
    assert_eq!(screen.theme_groups()[0].1, "Change theme");
}

#[test]
fn views_cover_loading_empty_failed_no_permission_and_disconnected() {
    let mut fixture = load_fixture();
    fixture.connection = "loading".into();
    assert_eq!(Screen::new(fixture).view_state(), ViewState::Loading);
    let mut fixture = load_fixture();
    fixture.environments.clear();
    let mut screen = Screen::new(fixture);
    screen.environment = None;
    assert_eq!(screen.view_state(), ViewState::Empty);
    let mut fixture = load_fixture();
    fixture.connection = "failed".into();
    assert_eq!(
        Screen::new(fixture).view_state(),
        ViewState::Failed(strings::FAILED.into())
    );
    let mut fixture = load_fixture();
    fixture.can_use = false;
    assert_eq!(Screen::new(fixture).view_state(), ViewState::NoPermission);
    let mut screen = Screen::new(load_fixture());
    screen.environment = Some("env-2".into());
    assert_eq!(screen.view_state(), ViewState::Disconnected);
    assert!(!screen.can_browse());
    assert!(screen.browse_rows().is_empty());
}

#[test]
fn long_palette_only_draws_visible_window() {
    let mut fixture = load_fixture();
    for n in 0..3000 {
        let mut item = fixture.commands[0].clone();
        item.id = format!("cmd-{n}");
        item.keywords.push(format!("k{n}"));
        fixture.commands.push(item);
    }
    let mut screen = Screen::new(fixture);
    assert_eq!(screen.visible_rows().len(), VISIBLE_ROWS);
    screen.visible_rows += VISIBLE_ROWS;
    assert_eq!(screen.visible_rows().len(), VISIBLE_ROWS * 2);
    assert_eq!(screen.rows().item_values.len(), 3006);
}

#[test]
fn retry_clears_error_and_keeps_secondary_limit() {
    let mut screen = Screen::new(load_fixture());
    let mut calls = Calls::default();
    screen.error = Some("x".into());
    screen.retry(&mut calls);
    assert!(screen.error.is_none());
    assert_eq!(calls.log, vec![Callback::SearchHost(String::new())]);
    screen.secondary_expanded = true;
    assert_eq!(screen.secondary_items().len(), 0);
    screen.secondary_expanded = false;
    assert_eq!(screen.secondary_items().len(), 0);
}

#[test]
fn strings_match_web_sources() {
    let checks = [
        ("CommandPalette.tsx", "Change theme"),
        (
            "CommandPalette.tsx",
            "No connected environment can add a project",
        ),
        (
            "CommandPalette.tsx",
            "This connection cannot browse host folders.",
        ),
        (
            "CommandPaletteResults.tsx",
            "No matching commands, projects, or threads.",
        ),
        ("CommandPaletteProjectItems.tsx", "Local folder"),
        (
            "CommandPaletteThemeItems.tsx",
            "Couldn't save theme selection",
        ),
    ];
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../../apps/web/src/components");
    if !root.join("CommandPalette.logic.ts").exists() {
        return;
    }
    for (file, text) in checks {
        let source = std::fs::read_to_string(root.join(file)).unwrap();
        assert!(source.contains(text), "string no longer matches {file}");
    }
}
