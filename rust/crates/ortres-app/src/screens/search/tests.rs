use std::future::Future as _;
use std::sync::{Arc, Mutex};
use std::task::{Context as TaskContext, Poll};

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::*;
use serde_json::json;

use core::prelude::v1::test;

use super::*;
use crate::theme::Theme;

fn ready<T: 'static>(task: Task<T>) -> T {
    let mut task = std::pin::pin!(task);
    match task
        .as_mut()
        .poll(&mut TaskContext::from_waker(std::task::Waker::noop()))
    {
        Poll::Ready(output) => output,
        Poll::Pending => panic!("the task has not finished; run the executor first"),
    }
}

fn sink() -> (Arc<Mutex<Vec<SearchAction>>>, OnAction) {
    let actions = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&actions);
    let on_action: OnAction = Arc::new(move |action| sink.lock().unwrap().push(action));
    (actions, on_action)
}

fn file(path: &str) -> ProjectEntry {
    ProjectEntry {
        path: path.to_owned(),
        kind: ProjectEntryKind::File,
    }
}

fn directory(path: &str) -> ProjectEntry {
    ProjectEntry {
        path: path.to_owned(),
        kind: ProjectEntryKind::Directory,
    }
}

fn content_match(
    path: &str,
    line_number: u32,
    line_content: &str,
    ranges: &[(usize, usize)],
) -> ContentMatch {
    ContentMatch {
        path: path.to_owned(),
        line_number,
        line_content: line_content.to_owned(),
        match_ranges: ranges
            .iter()
            .map(|(start, end)| MatchRange {
                start: *start,
                end: *end,
            })
            .collect(),
    }
}

#[test]
fn project_file_picker_matches_follow_web_cases() {
    let fuzzy_entries = vec![
        file("src/TestFlags.tsx"),
        file("src/SubtestFlow.tsx"),
        file("src/useSubtestFlags.ts"),
        file("src/useSubtestFlags/useTabActivity.ts"),
    ];
    let names: Vec<String> =
        get_project_file_picker_matches(&fuzzy_entries, "testf", PROJECT_FILE_PICKER_RESULT_LIMIT)
            .into_iter()
            .map(|matched| matched.name)
            .collect();
    assert_eq!(
        names,
        [
            "TestFlags.tsx",
            "SubtestFlow.tsx",
            "useSubtestFlags.ts",
            "useTabActivity.ts"
        ]
        .map(str::to_owned)
        .to_vec()
    );
    let first = &get_project_file_picker_matches(&fuzzy_entries, "tsfl", 200)[0];
    assert_eq!(first.name, "TestFlags.tsx");
    assert_eq!(first.name_match_indices, [0, 2, 4, 5]);
    assert_eq!(first.path, "src/TestFlags.tsx");
    assert_eq!(first.path_match_indices, [4, 6, 8, 9]);

    let prefix = &get_project_file_picker_matches(&[file("src/index.ts")], "@/src", 200)[0];
    assert_eq!(prefix.path_match_indices, [0, 1, 2]);

    let turkish = [file("icons/İ-logo.svg")];
    let indices = |query: &str| {
        let matched = &get_project_file_picker_matches(&turkish, query, 200)[0];
        (
            matched.name_match_indices.clone(),
            matched.path_match_indices.clone(),
        )
    };
    assert_eq!(indices("logo"), (vec![2, 3, 4, 5], vec![8, 9, 10, 11]));
    assert_eq!(indices("İ"), (vec![0], vec![0, 6]));

    let entries = vec![
        directory("src"),
        file("src/app.ts"),
        file("src/main.ts"),
        file("src/lib.ts"),
    ];
    assert_eq!(get_project_file_picker_matches(&entries, "", 0).len(), 0);
    let limited = get_project_file_picker_matches(&entries, "", 1);
    assert_eq!(limited.len(), 1);
    assert_eq!(limited[0].path, "src/app.ts");
    assert_eq!(limited[0].name_match_indices, Vec::<usize>::new());
    let all = get_project_file_picker_matches(&entries, "", 200);
    assert_eq!(all.len(), 3);
    assert_eq!(all[0].name, "app.ts");
    let unmatched = &get_project_file_picker_matches(&[file("src/app.ts")], "zzz", 200)[0];
    assert_eq!(unmatched.name, "app.ts");
    assert_eq!(unmatched.name_match_indices, Vec::<usize>::new());
    assert_eq!(unmatched.path_match_indices, Vec::<usize>::new());

    assert_eq!(normalize_file_query("  @./src  "), "src");
    assert_eq!(normalize_file_query("My File "), "myfile");
    assert_eq!(normalize_file_query("   "), "");
}

#[test]
fn normalizes_and_splits_search_highlights_like_the_web() {
    let line = "let value = 1;";
    let ranges = [
        MatchRange { start: 10, end: 3 },
        MatchRange { start: 0, end: 2 },
        MatchRange { start: 2, end: 5 },
        MatchRange { start: 4, end: 6 },
        MatchRange { start: 50, end: 60 },
        MatchRange { start: 12, end: 99 },
    ];
    assert_eq!(
        normalize_match_ranges(line, &ranges),
        vec![
            MatchRange { start: 0, end: 6 },
            MatchRange { start: 12, end: 14 }
        ]
    );

    let tokens = [
        CodeToken {
            content: "const".to_owned(),
            offset: 0,
            color: None,
            font_style: 0,
        },
        CodeToken {
            content: " search".to_owned(),
            offset: 5,
            color: None,
            font_style: 0,
        },
    ];
    let segments =
        split_line_into_segments("const search", &[MatchRange { start: 3, end: 8 }], &tokens);
    let summary: Vec<(String, bool, usize, usize, usize)> = segments
        .iter()
        .map(|segment| {
            (
                segment.content.clone(),
                segment.is_match,
                segment.start,
                segment.end,
                segment.token_index,
            )
        })
        .collect();
    assert_eq!(
        summary,
        vec![
            ("con".to_owned(), false, 0, 3, 0),
            ("st".to_owned(), true, 3, 5, 0),
            (" se".to_owned(), true, 5, 8, 1),
            ("arch".to_owned(), false, 8, 12, 1),
        ]
    );

    let fallback = highlighted_line_segments("alpha beta", &[MatchRange { start: 6, end: 10 }]);
    let contents: Vec<(String, bool)> = fallback
        .iter()
        .map(|segment| (segment.content.clone(), segment.is_match))
        .collect();
    assert_eq!(
        contents,
        vec![("alpha ".to_owned(), false), ("beta".to_owned(), true),]
    );

    let model = SearchModel::recorded();
    let matched = &model.content.matches[0];
    let line_segments = highlighted_line_segments(&matched.line_content, &matched.match_ranges);
    assert_eq!(
        line_segments
            .iter()
            .map(|segment| segment.content.as_str())
            .collect::<String>(),
        matched.line_content
    );
    assert_eq!(
        line_segments
            .iter()
            .filter(|segment| segment.is_match)
            .map(|segment| segment.content.as_str())
            .collect::<Vec<_>>(),
        vec!["useSearch"]
    );
    let turkish = highlighted_line_segments("İ-logo", &[MatchRange { start: 2, end: 6 }]);
    assert_eq!(
        turkish
            .iter()
            .map(|segment| (segment.content.as_str(), segment.is_match))
            .collect::<Vec<_>>(),
        vec![("İ-", false), ("logo", true)]
    );
}

#[test]
fn content_grouping_paths_and_window_follow_the_web_dialog() {
    assert_eq!(
        split_content_path("src/useSearch.ts"),
        ("useSearch.ts".to_owned(), "src".to_owned())
    );
    assert_eq!(
        split_content_path("a.ts"),
        ("a.ts".to_owned(), String::new())
    );

    let model = SearchModel::recorded();
    let groups = model.content_groups();
    let paths: Vec<&str> = groups.iter().map(|group| group.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            "src/useSearch.ts",
            "src/search/SearchDialog.tsx",
            "docs/search-notes.md"
        ]
    );
    assert_eq!(groups[0].matches.len(), 2);
    assert_eq!(groups[0].matches[0].0, 0);
    assert_eq!(groups[0].matches[1].0, 1);
    assert_eq!(groups[1].matches[0].0, 2);
    assert_eq!(groups[2].matches[0].0, 3);
    assert_eq!(model.content.file_count(), 3);
    assert_eq!(
        model.content.status(),
        Some(ContentStatus::Results {
            results: 4,
            files: 3
        })
    );
    assert!(model.content.can_open_matches());
    assert!(model.content.show_search_status());

    let mut large = ContentSearchState::default();
    large.can_read_files = true;
    for line in 0..250 {
        large
            .matches
            .push(content_match("src/app.ts", line + 1, "line", &[(0, 4)]));
    }
    large.selected_index = 0;
    large.visible_count = VISIBLE_MATCH_WINDOW;
    assert_eq!(large.effective_visible_count(), 100);
    assert!(large.has_more());
    assert_eq!(
        group_content_matches(&large.matches, 100)[0].matches.len(),
        100
    );
    assert!(large.select_index(99));
    assert_eq!(large.visible_count, 100);
    assert!(large.select_index(100));
    assert_eq!(large.visible_count, 200);
    assert!(large.select_index(150));
    assert_eq!(large.visible_count, 200);
    assert!(large.has_more());
    large.load_more();
    assert_eq!(large.visible_count, 300);
    assert!(!large.has_more());
    assert!(large.move_selection(1));
    assert_eq!(large.selected_index, 151);
    assert!(large.move_selection(-1));
    assert_eq!(large.selected_index, 150);
    large.selected_index = 0;
    large.visible_count = 100;
    assert!(large.move_selection(-1));
    assert_eq!(large.selected_index, 249);
    assert_eq!(large.visible_count, 349);
    assert!(!large.select_index(250));
    large.apply_result(
        vec![content_match("src/a.ts", 1, "a", &[(0, 1)])],
        false,
        false,
        None,
        false,
    );
    assert_eq!(large.selected_index, 0);
    assert_eq!(large.visible_count, 100);

    let status = |mut state: ContentSearchState| -> Option<ContentStatus> {
        state.can_read_files = true;
        state.has_query = true;
        state.status()
    };
    let mut priority = ContentSearchState::default();
    priority.is_pending = true;
    priority.error = Some("Failed.".to_owned());
    priority.invalid_regex = true;
    priority.truncated = true;
    assert_eq!(status(priority), Some(ContentStatus::Searching));
    let mut errored = ContentSearchState::default();
    errored.error = Some("Failed.".to_owned());
    errored.invalid_regex = true;
    errored.truncated = true;
    assert_eq!(
        status(errored),
        Some(ContentStatus::Error("Failed.".to_owned()))
    );
    let mut invalid = ContentSearchState::default();
    invalid.invalid_regex = true;
    invalid.truncated = true;
    assert_eq!(status(invalid), Some(ContentStatus::InvalidRegex));
    let mut truncated = ContentSearchState::default();
    truncated.truncated = true;
    truncated.matches = vec![
        content_match("a.ts", 1, "x", &[]),
        content_match("b.ts", 1, "x", &[]),
        content_match("b.ts", 2, "x", &[]),
    ];
    assert_eq!(
        status(truncated),
        Some(ContentStatus::Truncated {
            results: 3,
            files: 2
        })
    );
    let mut hidden = ContentSearchState::default();
    hidden.has_query = true;
    assert_eq!(hidden.status(), None);

    let mut checking = ContentSearchState::default();
    checking.is_checking_access = true;
    checking.can_read_files = false;
    assert_eq!(checking.empty_message(), copy::CHECKING_FILE_ACCESS);
    let mut denied = ContentSearchState::default();
    denied.can_read_files = false;
    assert_eq!(denied.empty_message(), copy::CANNOT_SEARCH_HOST_FILES);
    denied.error = Some(copy::ENVIRONMENT_NOT_CONNECTED.to_owned());
    assert_eq!(denied.empty_message(), copy::ENVIRONMENT_NOT_CONNECTED);
    let mut searched = ContentSearchState::default();
    searched.can_read_files = true;
    searched.has_query = true;
    assert_eq!(searched.empty_message(), copy::NO_RESULTS_FOUND);
    searched.has_query = false;
    assert_eq!(searched.empty_message(), copy::TYPE_TO_SEARCH);
    searched.has_query = true;
    searched.is_pending = true;
    assert_eq!(searched.empty_message(), copy::TYPE_TO_SEARCH);

    let mut state = ContentSearchState::default();
    state.can_read_files = true;
    state.begin_query("needle ".to_owned());
    assert_eq!(state.query, "needle ");
    assert!(state.has_query);
    assert!(state.is_pending);
    assert!(state.matches.is_empty());
    assert_eq!(state.selected_index, 0);
    assert_eq!(state.visible_count, 100);
    assert_eq!(state.empty_message(), copy::TYPE_TO_SEARCH);
    state.begin_query("   ".to_owned());
    assert!(!state.has_query);
    assert!(!state.is_pending);
    assert_eq!(state.empty_message(), copy::TYPE_TO_SEARCH);
}

#[test]
fn content_callbacks_and_options_follow_the_web_dialog() {
    let (actions, on_action) = sink();
    let mut model = SearchModel::recorded();
    assert_eq!(model.content_placeholder(), "Search in demo-project");
    assert_eq!(
        model.content_aria_label(),
        "Search file contents in demo-project"
    );
    assert_eq!(
        model.content_action(),
        Some(SearchAction::SearchContent {
            environment_id: "local".to_owned(),
            cwd: "demo-project".to_owned(),
            query: "search".to_owned(),
            case_sensitive: false,
            whole_word: false,
            use_regex: false,
        })
    );
    assert!(model.toggle_content_option(ContentOption::CaseSensitive, &on_action));
    assert!(model.content.case_sensitive);
    assert!(model.content.is_pending);
    assert!(model.content.matches.is_empty());
    let expected = SearchAction::SearchContent {
        environment_id: "local".to_owned(),
        cwd: "demo-project".to_owned(),
        query: "search".to_owned(),
        case_sensitive: true,
        whole_word: false,
        use_regex: false,
    };
    assert_eq!(actions.lock().unwrap().last(), Some(&expected));
    assert_eq!(model.content.empty_message(), copy::TYPE_TO_SEARCH);
    assert!(model.toggle_content_option(ContentOption::WholeWord, &on_action));
    assert!(model.toggle_content_option(ContentOption::UseRegex, &on_action));
    assert!(model.content.whole_word && model.content.use_regex);
    let actions_before = actions.lock().unwrap().len();
    model.content_set_query("   ".to_owned(), &on_action);
    assert_eq!(actions.lock().unwrap().len(), actions_before);
    assert_eq!(model.content_placeholder(), "Search in demo-project");
    model.content_set_query("flags".to_owned(), &on_action);
    assert!(model.content.is_pending);
    assert!(model.content.matches.is_empty());
    let expected = SearchAction::SearchContent {
        environment_id: "local".to_owned(),
        cwd: "demo-project".to_owned(),
        query: "flags".to_owned(),
        case_sensitive: true,
        whole_word: true,
        use_regex: true,
    };
    assert_eq!(actions.lock().unwrap().last(), Some(&expected));

    let mut denied = SearchModel::recorded();
    denied.content.can_read_files = false;
    let before = actions.lock().unwrap().len();
    assert!(!denied.toggle_content_option(ContentOption::CaseSensitive, &on_action));
    denied.content_set_query("flags".to_owned(), &on_action);
    assert_eq!(actions.lock().unwrap().len(), before);
    assert!(!denied.content.case_sensitive);
    assert_eq!(denied.content_action(), None);

    let mut empty = SearchModel::from_fixture(&json!({}));
    assert!(empty.target.is_none());
    assert_eq!(empty.content_aria_label(), copy::SEARCH_PROJECT_CONTENTS);
    assert_eq!(
        empty.content_placeholder(),
        copy::SEARCH_PROJECT_CONTENTS_PLACEHOLDER
    );
    assert!(!empty.toggle_content_option(ContentOption::CaseSensitive, &on_action));
    assert_eq!(
        empty.content_empty_message(),
        copy::CANNOT_SEARCH_HOST_FILES
    );
}

#[test]
fn content_keyboard_ignores_composition_and_opens_files() {
    let (actions, on_action) = sink();
    let mut model = SearchModel::recorded();
    assert_eq!(model.content.selected_index, 0);

    assert!(!model.handle_key(SearchKey::ArrowDown, true, false, &on_action));
    assert_eq!(model.content.selected_index, 0);
    assert!(!model.handle_key(SearchKey::ArrowDown, false, true, &on_action));
    assert_eq!(model.content.selected_index, 0);
    assert!(!model.handle_key(SearchKey::Enter, true, false, &on_action));
    assert!(!model.handle_key(SearchKey::Enter, false, true, &on_action));
    assert!(actions.lock().unwrap().is_empty());

    assert!(model.handle_key(SearchKey::ArrowDown, false, false, &on_action));
    assert_eq!(model.content.selected_index, 1);
    assert!(model.handle_key(SearchKey::ArrowUp, false, false, &on_action));
    assert_eq!(model.content.selected_index, 0);
    assert!(model.handle_key(SearchKey::ArrowUp, false, false, &on_action));
    assert_eq!(model.content.selected_index, 3);
    assert!(model.handle_key(SearchKey::ArrowDown, false, false, &on_action));
    assert_eq!(model.content.selected_index, 0);
    assert!(model.content_select(1));
    assert_eq!(model.content.selected_index, 1);

    assert!(model.handle_key(SearchKey::Enter, false, false, &on_action));
    let actions_so_far = actions.lock().unwrap().clone();
    assert_eq!(
        actions_so_far,
        vec![
            SearchAction::Close,
            SearchAction::OpenFile {
                environment_id: "local".to_owned(),
                path: "src/useSearch.ts".to_owned(),
                line_number: Some(40),
            },
        ]
    );
    assert!(!model.open);

    let mut read_denied = SearchModel::recorded();
    if let Some(target) = &mut read_denied.target {
        target.filesystem_read = false;
    }
    let (denied_actions, denied_on_action) = sink();
    assert!(read_denied.handle_key(SearchKey::Enter, false, false, &denied_on_action));
    assert!(denied_actions.lock().unwrap().is_empty());
    assert!(read_denied.open);
    assert!(!read_denied.content_open_selected(&denied_on_action));

    let mut pending = SearchModel::recorded();
    pending.content.is_pending = true;
    let (pending_actions, pending_on_action) = sink();
    assert!(pending.handle_key(SearchKey::Enter, false, false, &pending_on_action));
    assert!(pending_actions.lock().unwrap().is_empty());
    assert!(pending.open);
    assert!(pending.handle_key(SearchKey::ArrowDown, false, false, &pending_on_action));
    assert_eq!(pending.content.selected_index, 1);

    let mut errored = SearchModel::recorded();
    errored.content.error = Some("Failed.".to_owned());
    assert!(errored.handle_key(SearchKey::Enter, false, false, &on_action));
    assert!(errored.open);

    let mut no_matches = SearchModel::recorded();
    no_matches.content.matches.clear();
    assert!(!no_matches.handle_key(SearchKey::ArrowDown, false, false, &on_action));
    assert!(!no_matches.handle_key(SearchKey::Enter, false, false, &on_action));

    assert!(model.handle_key(SearchKey::Escape, false, false, &on_action));
    assert_eq!(model.mode, SearchMode::Command);
    let back = actions.lock().unwrap().last().cloned();
    assert_eq!(back, Some(SearchAction::Back));
}

#[test]
fn file_picker_model_follows_query_highlight_and_execution() {
    let (actions, on_action) = sink();
    let mut model = SearchModel::recorded();
    model.mode = SearchMode::Files;
    assert_eq!(model.files_aria_label(), copy::FILE_PICKER);
    assert_eq!(model.files_placeholder(), copy::SEARCH_FILES_PLACEHOLDER);

    let items = model.files_items();
    let names: Vec<&str> = items.iter().map(|item| item.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "TestFlags.tsx",
            "SubtestFlow.tsx",
            "useSubtestFlags.ts",
            "useTabActivity.ts"
        ]
    );
    assert!(model.files.has_matched_query());
    assert_eq!(model.files_highlighted_index(), Some(0));
    assert_eq!(
        model.files_highlighted_path().as_deref(),
        Some("src/TestFlags.tsx")
    );
    assert_eq!(model.files_visible_items().len(), 4);
    assert_eq!(model.files_items()[0].name_match_indices, [0, 1, 2, 3, 4]);

    assert!(!model.handle_key(SearchKey::ArrowDown, true, false, &on_action));
    assert_eq!(
        model.files_highlighted_path().as_deref(),
        Some("src/TestFlags.tsx")
    );
    assert!(model.handle_key(SearchKey::ArrowDown, false, false, &on_action));
    assert_eq!(
        model.files_highlighted_path().as_deref(),
        Some("src/SubtestFlow.tsx")
    );
    assert!(model.handle_key(SearchKey::ArrowUp, false, false, &on_action));
    assert_eq!(
        model.files_highlighted_path().as_deref(),
        Some("src/TestFlags.tsx")
    );
    assert!(model.handle_key(SearchKey::ArrowUp, false, false, &on_action));
    assert_eq!(
        model.files_highlighted_path().as_deref(),
        Some("src/useSubtestFlags/useTabActivity.ts")
    );
    assert!(model.handle_key(SearchKey::ArrowDown, false, false, &on_action));
    assert_eq!(
        model.files_highlighted_path().as_deref(),
        Some("src/TestFlags.tsx")
    );

    assert!(model.handle_key(SearchKey::Enter, false, false, &on_action));
    let executed = actions.lock().unwrap().clone();
    assert_eq!(
        executed,
        vec![
            SearchAction::Close,
            SearchAction::OpenFile {
                environment_id: "local".to_owned(),
                path: "src/TestFlags.tsx".to_owned(),
                line_number: None,
            },
        ]
    );
    assert!(!model.open);

    let mut querying = SearchModel::recorded();
    querying.mode = SearchMode::Files;
    querying.files_set_query("flags".to_owned(), &on_action);
    assert_eq!(querying.files.query, "flags");
    assert!(querying.files.is_pending);
    assert_eq!(querying.files.highlighted_item_value, None);
    assert!(querying.files_items().is_empty());
    assert_eq!(
        querying.files_empty_message(),
        copy::SEARCHING_WORKSPACE_FILES
    );
    let expected_search = SearchAction::SearchFiles {
        environment_id: "local".to_owned(),
        cwd: "demo-project".to_owned(),
        query: "flags".to_owned(),
        limit: PROJECT_FILE_PICKER_RESULT_LIMIT,
    };
    assert_eq!(actions.lock().unwrap().last(), Some(&expected_search));
    querying.files_set_query(String::new(), &on_action);
    assert_eq!(
        querying.files_empty_message(),
        copy::INDEXING_WORKSPACE_FILES
    );
    querying
        .files
        .apply_result(vec![file("src/Flags.ts")], "flags".to_owned(), false, None);
    assert!(!querying.files.is_pending);
    assert_eq!(querying.files_items().len(), 1);
    assert_eq!(
        querying.files_items()[0].name_match_indices,
        [0, 1, 2, 3, 4]
    );
    querying.files_set_query("other".to_owned(), &on_action);
    querying
        .files
        .apply_result(vec![file("src/Flags.ts")], "other".to_owned(), false, None);
    assert_eq!(
        querying.files_items()[0].name_match_indices,
        Vec::<usize>::new()
    );
    assert_eq!(querying.files_empty_message(), copy::NO_MATCHING_FILES);
    querying.files.query = "   ".to_owned();
    querying.files.matched_query = "   ".to_owned();
    assert!(!querying.files.has_matched_query());
    assert_eq!(querying.files_empty_message(), copy::NO_FILES_FOUND);

    let mut failed = FilePickerState::default();
    failed.error = Some(copy::WORKSPACE_QUERY_FAILED.to_owned());
    assert_eq!(failed.empty_state_message(), copy::WORKSPACE_QUERY_FAILED);
    failed.error = Some(String::new());
    assert_eq!(failed.empty_state_message(), copy::NO_FILES_FOUND);
    failed.query = "test".to_owned();
    assert_eq!(failed.empty_state_message(), copy::NO_MATCHING_FILES);
    failed.is_pending = true;
    assert_eq!(
        failed.empty_state_message(),
        copy::SEARCHING_WORKSPACE_FILES
    );

    let mut large = FilePickerState::default();
    for index in 0..250 {
        large.entries.push(file(&format!("src/file-{index:03}.ts")));
    }
    large.matched_query = String::new();
    large.visible_count = FILE_PICKER_VISIBLE_WINDOW;
    assert_eq!(large.items().len(), PROJECT_FILE_PICKER_RESULT_LIMIT);
    assert_eq!(large.visible_items().len(), 100);
    assert!(large.has_more());
    large.highlighted_item_value = Some("file:src/file-150.ts".to_owned());
    assert_eq!(large.highlighted_index(&large.items()), Some(150));
    assert_eq!(
        large.visible_items().len(),
        PROJECT_FILE_PICKER_RESULT_LIMIT
    );
    assert!(!large.has_more());
    large.highlighted_item_value = None;
    large.visible_count = FILE_PICKER_VISIBLE_WINDOW;
    large.load_more();
    assert_eq!(large.visible_items().len(), 200);

    let (blank_actions, blank_on_action) = sink();
    let mut blank = SearchModel::recorded();
    blank.mode = SearchMode::Files;
    blank.target = None;
    assert_eq!(blank.files_empty_message(), copy::OPEN_PROJECT_TO_SEARCH);
    assert!(!blank.handle_key(SearchKey::ArrowDown, false, false, &blank_on_action));
    assert!(!blank.handle_key(SearchKey::Enter, false, false, &blank_on_action));
    assert!(blank_actions.lock().unwrap().is_empty());
    assert!(blank.handle_key(SearchKey::Escape, false, false, &blank_on_action));
    assert_eq!(blank.mode, SearchMode::Command);
    let back = blank_actions.lock().unwrap().last().cloned();
    assert_eq!(back, Some(SearchAction::Back));

    let mut highlight = SearchModel::recorded();
    highlight.files_highlight("src/useSubtestFlags.ts");
    assert_eq!(highlight.files_highlighted_index(), Some(2));
    assert_eq!(
        highlight.files_highlighted_path().as_deref(),
        Some("src/useSubtestFlags.ts")
    );
}

#[test]
fn palette_ui_search_state_and_rows_follow_web_cases() {
    let root = PaletteUiState {
        open: true,
        mode: SearchMode::Command,
        open_intent: None,
        session: 0,
        parent_search: None,
        restored_search: None,
    };
    let mut state = PaletteUiState {
        mode: SearchMode::Files,
        ..root.clone()
    };
    state = reduce_palette_ui_state(
        state,
        PaletteUiAction::OpenSearch {
            query: "https://example.test/pull/7".to_owned(),
        },
    );
    assert!(state.open);
    assert_eq!(state.mode, SearchMode::Command);
    assert_eq!(state.session, 1);
    assert_eq!(
        state.open_intent,
        Some(PaletteOpenIntent::Search {
            query: "https://example.test/pull/7".to_owned()
        })
    );
    state = reduce_palette_ui_state(
        state,
        PaletteUiAction::OpenSearch {
            query: "https://example.test/pull/8".to_owned(),
        },
    );
    assert_eq!(state.session, 2);
    let closed = reduce_palette_ui_state(state, PaletteUiAction::SetOpen { open: false });
    assert!(!closed.open);
    assert_eq!(closed.open_intent, None);
    assert_eq!(closed.session, 2);

    let mut switching = PaletteUiState {
        open: false,
        mode: SearchMode::Command,
        open_intent: None,
        session: 0,
        parent_search: None,
        restored_search: None,
    };
    switching = reduce_palette_ui_state(switching, PaletteUiAction::OpenNewThreadIn);
    assert!(switching.open);
    assert_eq!(switching.open_intent, Some(PaletteOpenIntent::NewThreadIn));
    assert_eq!(switching.session, 1);
    switching = reduce_palette_ui_state(
        switching,
        PaletteUiAction::ToggleMode {
            mode: SearchMode::Files,
        },
    );
    assert_eq!(switching.mode, SearchMode::Files);
    assert_eq!(switching.open_intent, None);
    assert_eq!(switching.session, 1);
    switching = reduce_palette_ui_state(switching, PaletteUiAction::OpenAddProject);
    assert_eq!(switching.mode, SearchMode::Command);
    assert_eq!(switching.open_intent, Some(PaletteOpenIntent::AddProject));
    assert_eq!(switching.session, 2);
    switching = reduce_palette_ui_state(
        switching,
        PaletteUiAction::ToggleMode {
            mode: SearchMode::Files,
        },
    );
    switching = reduce_palette_ui_state(
        switching,
        PaletteUiAction::ToggleMode {
            mode: SearchMode::Files,
        },
    );
    assert!(!switching.open);
    assert_eq!(switching.mode, SearchMode::Files);

    let context = PaletteReturnContext {
        query: "linked thread".to_owned(),
    };
    for mode in [SearchMode::Files, SearchMode::Content] {
        let child = reduce_palette_ui_state(
            root.clone(),
            PaletteUiAction::OpenChildSearch {
                mode: mode.clone(),
                context: context.clone(),
            },
        );
        assert_eq!(child.mode, mode);
        assert_eq!(child.parent_search, Some(context.clone()));
        let returned = reduce_palette_ui_state(child, PaletteUiAction::BackToCommand);
        assert!(returned.open);
        assert_eq!(returned.mode, SearchMode::Command);
        assert_eq!(returned.parent_search, None);
        assert_eq!(returned.restored_search, Some(context.clone()));
        assert_eq!(
            reduce_palette_ui_state(returned.clone(), PaletteUiAction::BackToCommand),
            returned
        );
    }
    let child = PaletteUiState {
        parent_search: Some(context.clone()),
        ..root.clone()
    };
    let closed_child = PaletteUiState {
        mode: SearchMode::Files,
        parent_search: Some(context.clone()),
        ..root.clone()
    };
    let closed_child =
        reduce_palette_ui_state(closed_child, PaletteUiAction::SetOpen { open: false });
    assert!(!closed_child.open);
    assert_eq!(closed_child.mode, SearchMode::Files);
    assert_eq!(closed_child.parent_search, None);
    assert_eq!(closed_child.restored_search, None);
    let reopened = reduce_palette_ui_state(
        closed_child.clone(),
        PaletteUiAction::SetOpen { open: true },
    );
    assert!(reopened.open);
    assert_eq!(reopened.mode, SearchMode::Command);
    assert_eq!(reopened.parent_search, None);
    assert_eq!(reopened.restored_search, None);
    assert_eq!(reopened.session, child.session);

    let mut search = create_palette_search_state(">new thread");
    search = reduce_palette_search_state(
        search,
        PaletteSearchAction::Push {
            initial_query: None,
        },
    );
    assert_eq!(search.query, "");
    assert_eq!(search.views.len(), 1);
    search = reduce_palette_search_state(
        search,
        PaletteSearchAction::Query("remote project".to_owned()),
    );
    search = reduce_palette_search_state(
        search,
        PaletteSearchAction::Push {
            initial_query: Some("~/".to_owned()),
        },
    );
    assert_eq!(search.query, "~/");
    search = reduce_palette_search_state(search, PaletteSearchAction::Query(String::new()));
    search = reduce_palette_search_state(search, PaletteSearchAction::Back);
    assert_eq!(search.query, "remote project");
    assert_eq!(search.views.len(), 1);
    search = reduce_palette_search_state(search, PaletteSearchAction::Back);
    assert_eq!(search.query, ">new thread");
    assert!(search.views.is_empty());
    search = reduce_palette_search_state(
        search,
        PaletteSearchAction::Push {
            initial_query: None,
        },
    );
    search = reduce_palette_search_state(
        search,
        PaletteSearchAction::Reset {
            query: "fresh".to_owned(),
        },
    );
    search = reduce_palette_search_state(search, PaletteSearchAction::Back);
    assert_eq!(search.query, "fresh");
    assert!(search.views.is_empty());

    let groups = vec![PaletteGroup {
        value: "project-files".to_owned(),
        label: "demo-project".to_owned(),
        items: vec![
            PaletteGroupItem {
                value: "file:a".to_owned(),
                disabled: false,
            },
            PaletteGroupItem {
                value: "file:b".to_owned(),
                disabled: true,
            },
            PaletteGroupItem {
                value: "file:c".to_owned(),
                disabled: false,
            },
        ],
    }];
    let rows = build_palette_rows(&groups);
    assert_eq!(
        rows.rows,
        vec![
            PaletteRow::Label {
                key: "group:project-files".to_owned(),
                label: "demo-project".to_owned(),
                first: true
            },
            PaletteRow::Item {
                key: "project-files:file:a".to_owned(),
                value: "file:a".to_owned(),
                item_index: Some(0)
            },
            PaletteRow::Item {
                key: "project-files:file:b".to_owned(),
                value: "file:b".to_owned(),
                item_index: None
            },
            PaletteRow::Item {
                key: "project-files:file:c".to_owned(),
                value: "file:c".to_owned(),
                item_index: Some(1)
            },
        ]
    );
    assert_eq!(rows.item_values, vec!["file:a", "file:c"]);
    assert_eq!(rows.row_index_by_item_index, vec![1, 3]);
    assert_eq!(find_highlighted_palette_item(&groups, Some("file:b")), None);
    assert_eq!(
        find_highlighted_palette_item(&groups, Some("file:c")).map(|item| item.value.as_str()),
        Some("file:c")
    );
    assert_eq!(find_highlighted_palette_item(&groups, None), None);
}

#[test]
fn fuzzy_text_parts_and_counts_match_the_web() {
    assert_eq!(
        fuzzy_text_parts("TestFlags.tsx", &[0, 2, 4, 5], false),
        vec![("TestFlags.tsx".to_owned(), false)]
    );
    assert_eq!(
        fuzzy_text_parts("TestFlags.tsx", &[0, 2, 4], true),
        vec![
            ("T".to_owned(), true),
            ("e".to_owned(), false),
            ("s".to_owned(), true),
            ("t".to_owned(), false),
            ("F".to_owned(), true),
            ("lags.tsx".to_owned(), false),
        ]
    );
    assert_eq!(format_count(0), "0");
    assert_eq!(format_count(999), "999");
    assert_eq!(format_count(1000), "1,000");
    assert_eq!(format_count(1234567), "1,234,567");
    let model = SearchModel::recorded();
    assert_eq!(
        model.content.status(),
        Some(ContentStatus::Results {
            results: 4,
            files: 3
        })
    );
}

#[test]
fn recorded_fixture_is_sanitized_and_complete() {
    let model = SearchModel::recorded();
    assert!(model.open);
    assert_eq!(model.mode, SearchMode::Content);
    let target = model.target.as_ref().expect("recorded target");
    assert_eq!(target.environment_id, "local");
    assert_eq!(target.cwd, "demo-project");
    assert_eq!(target.project_name, "demo-project");
    assert!(target.filesystem_read);
    assert_eq!(model.content.query, "search");
    assert!(model.content.can_read_files);
    assert!(model.content.has_query);
    assert!(!model.content.is_pending);
    assert_eq!(model.content.matches.len(), 4);
    assert_eq!(model.content.file_count(), 3);
    assert_eq!(model.files.query, "testf");
    assert_eq!(model.files.matched_query, "testf");
    assert_eq!(model.files.entries.len(), 5);
    assert_eq!(model.files_items().len(), 4);

    let fixture = include_str!("fixture.json");
    for forbidden in [
        "/home/",
        "/Users/",
        "C:\\",
        "password",
        "Bearer ",
        "sk-",
        "ghp_",
        "-----BEGIN",
    ] {
        assert!(!fixture.contains(forbidden), "fixture contains {forbidden}");
    }

    let empty = SearchModel::from_fixture(&json!({}));
    assert!(empty.target.is_none());
    assert!(empty.mode == SearchMode::Content);
    assert_eq!(
        empty.content_empty_message(),
        copy::CANNOT_SEARCH_HOST_FILES
    );
    assert_eq!(empty.files_empty_message(), copy::OPEN_PROJECT_TO_SEARCH);
    assert_eq!(empty.files_items().len(), 0);
    assert_eq!(empty.files_placeholder(), copy::SEARCH_FILES_PLACEHOLDER);
    assert_eq!(empty.files_aria_label(), copy::FILE_PICKER);
    assert_eq!(empty.content_aria_label(), copy::SEARCH_PROJECT_CONTENTS);
    assert_eq!(
        empty.content_placeholder(),
        copy::SEARCH_PROJECT_CONTENTS_PLACEHOLDER
    );
}

#[test]
fn every_used_string_exists_in_web_sources() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../..");
    let mut sources = String::new();
    for file in [
        "apps/web/src/components/search/ProjectContentSearchDialog.tsx",
        "apps/web/src/components/search/HighlightedSearchLine.tsx",
        "apps/web/src/components/files/ProjectFilePicker.tsx",
        "apps/web/src/components/files/ProjectFilePicker.logic.ts",
        "apps/web/src/components/CommandPalette.logic.ts",
        "apps/web/src/components/CommandPaletteContent.tsx",
        "apps/web/src/components/files/projectFilesQueryState.ts",
        "apps/web/src/state/queries.ts",
        "packages/client-runtime/src/state/filesystem.ts",
    ] {
        sources.push_str(&std::fs::read_to_string(root.join(file)).unwrap_or_default());
    }
    let sources = sources.replace("<Var>", "").replace("</Var>", "");
    let squash = |text: &str| text.split_whitespace().collect::<String>();
    let sources = squash(&sources);
    for text in [
        copy::SEARCH_PROJECT_CONTENTS,
        copy::SEARCH_PROJECT_CONTENTS_PLACEHOLDER,
        copy::BACK,
        copy::OPEN_FILE,
        copy::OPEN_PROJECT_TO_SEARCH,
        copy::SEARCH_FILE_CONTENTS_IN,
        copy::MATCH_CASE,
        copy::MATCH_WHOLE_WORD,
        copy::USE_REGULAR_EXPRESSION,
        copy::SEARCH_IN,
        copy::SEARCHING,
        copy::INVALID_REGULAR_EXPRESSION,
        copy::RESULTS_TRUNCATED,
        copy::RESULTS_COUNT,
        copy::CHECKING_FILE_ACCESS,
        copy::NO_RESULTS_FOUND,
        copy::TYPE_TO_SEARCH,
        copy::NAVIGATE,
        copy::ENTER,
        copy::ESC,
        copy::SEARCHING_WORKSPACE_FILES,
        copy::INDEXING_WORKSPACE_FILES,
        copy::NO_MATCHING_FILES,
        copy::NO_FILES_FOUND,
        copy::FILE_PICKER,
        copy::SEARCH_FILES_PLACEHOLDER,
        copy::WORKSPACE_QUERY_FAILED,
        copy::CANNOT_READ_HOST_FILES,
        copy::CANNOT_SEARCH_HOST_FILES,
        copy::ENVIRONMENT_NOT_CONNECTED,
    ] {
        assert!(
            sources.contains(&squash(text)),
            "copy is not from the web app: {text}"
        );
    }
}

#[gpui_kit::test]
fn renders_both_dialogs_and_states_in_light_and_dark(cx: &mut TestAppContext) {
    cx.update(gpui_kit::init);
    let (_, noop) = sink();

    let mut content_loading = SearchModel::recorded();
    content_loading.content.is_pending = true;
    let mut checking_access = SearchModel::recorded();
    checking_access.content.is_checking_access = true;
    checking_access.content.can_read_files = false;
    checking_access.content.has_query = false;
    checking_access.content.matches.clear();
    let mut content_empty_query = SearchModel::recorded();
    content_empty_query.content.query = String::new();
    content_empty_query.content.has_query = false;
    content_empty_query.content.matches.clear();
    let mut content_no_results = SearchModel::recorded();
    content_no_results.content.query = "zzz".to_owned();
    content_no_results.content.matches.clear();
    let mut content_error = SearchModel::recorded();
    content_error.content.error = Some("Search backend failed.".to_owned());
    content_error.content.matches.clear();
    let mut content_invalid_regex = SearchModel::recorded();
    content_invalid_regex.content.use_regex = true;
    content_invalid_regex.content.invalid_regex = true;
    content_invalid_regex.content.matches.clear();
    let mut content_truncated = SearchModel::recorded();
    content_truncated.content.truncated = true;
    let mut content_no_permission = SearchModel::recorded();
    content_no_permission.content.can_read_files = false;
    content_no_permission.content.matches.clear();
    let mut content_disconnected = SearchModel::recorded();
    content_disconnected.content.can_read_files = false;
    content_disconnected.content.error = Some(copy::ENVIRONMENT_NOT_CONNECTED.to_owned());
    content_disconnected.content.matches.clear();
    let mut content_selected = SearchModel::recorded();
    content_selected.content.selected_index = 1;
    content_selected.content.case_sensitive = true;
    let mut content_no_target = SearchModel::recorded();
    content_no_target.target = None;
    let mut content_read_denied = SearchModel::recorded();
    if let Some(target) = &mut content_read_denied.target {
        target.filesystem_read = false;
    }

    let mut files = SearchModel::recorded();
    files.mode = SearchMode::Files;
    let mut files_indexing = SearchModel::recorded();
    files_indexing.mode = SearchMode::Files;
    files_indexing.files.query = String::new();
    files_indexing.files.matched_query = String::new();
    files_indexing.files.is_pending = true;
    files_indexing.files.entries.clear();
    let mut files_searching = SearchModel::recorded();
    files_searching.mode = SearchMode::Files;
    files_searching.files.is_pending = true;
    files_searching.files.entries.clear();
    let mut files_no_files = SearchModel::recorded();
    files_no_files.mode = SearchMode::Files;
    files_no_files.files.query = String::new();
    files_no_files.files.matched_query = String::new();
    files_no_files.files.entries.clear();
    let mut files_no_matching = SearchModel::recorded();
    files_no_matching.mode = SearchMode::Files;
    files_no_matching.files.query = "zzz".to_owned();
    files_no_matching.files.matched_query = "zzz".to_owned();
    files_no_matching.files.entries.clear();
    let mut files_error = SearchModel::recorded();
    files_error.mode = SearchMode::Files;
    files_error.files.error = Some(copy::WORKSPACE_QUERY_FAILED.to_owned());
    files_error.files.entries.clear();
    let mut files_no_permission = SearchModel::recorded();
    files_no_permission.mode = SearchMode::Files;
    files_no_permission.files.error = Some(copy::CANNOT_READ_HOST_FILES.to_owned());
    files_no_permission.files.entries.clear();
    let mut files_disconnected = SearchModel::recorded();
    files_disconnected.mode = SearchMode::Files;
    files_disconnected.files.error = Some(copy::ENVIRONMENT_NOT_CONNECTED.to_owned());
    files_disconnected.files.entries.clear();
    let mut files_no_target = SearchModel::recorded();
    files_no_target.mode = SearchMode::Files;
    files_no_target.target = None;
    let mut files_highlighted = SearchModel::recorded();
    files_highlighted.mode = SearchMode::Files;
    files_highlighted.files.highlighted_item_value = Some("file:src/SubtestFlow.tsx".to_owned());

    let models = [
        ("content", SearchModel::recorded()),
        ("content_loading", content_loading),
        ("checking_access", checking_access),
        ("content_empty_query", content_empty_query),
        ("content_no_results", content_no_results),
        ("content_error", content_error),
        ("content_invalid_regex", content_invalid_regex),
        ("content_truncated", content_truncated),
        ("content_no_permission", content_no_permission),
        ("content_disconnected", content_disconnected),
        ("content_selected", content_selected),
        ("content_no_target", content_no_target),
        ("content_read_denied", content_read_denied),
        ("files", files),
        ("files_indexing", files_indexing),
        ("files_searching", files_searching),
        ("files_no_files", files_no_files),
        ("files_no_matching", files_no_matching),
        ("files_error", files_error),
        ("files_no_permission", files_no_permission),
        ("files_disconnected", files_disconnected),
        ("files_no_target", files_no_target),
        ("files_highlighted", files_highlighted),
    ];
    for theme in [Theme::light(), Theme::dark()] {
        for (_, model) in &models {
            let opening =
                cx.update(|cx| open_screen(cx, theme.clone(), model.clone(), Arc::clone(&noop)));
            cx.run_until_parked();
            let (window, _) = ready(opening).expect("the search screen opens");
            cx.update_window(window, |_, window, cx| {
                window.render_frame(cx);
                window.remove_window();
            })
            .expect("the search screen draws");
            cx.run_until_parked();
        }
    }
    assert!(cx.update(|cx| cx.windows().is_empty()));
}
