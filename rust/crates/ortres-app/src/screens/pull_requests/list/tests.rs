use core::prelude::v1::test;

use super::*;

#[derive(Default)]
struct Calls {
    log: Vec<String>,
}

impl Callbacks for Calls {
    fn refresh(&mut self) {
        self.log.push("refresh".into());
    }
    fn load_more(&mut self, cursor: String) {
        self.log.push(format!("more:{cursor}"));
    }
    fn retry(&mut self) {
        self.log.push("retry".into());
    }
    fn open(&mut self, key: String) {
        self.log.push(format!("open:{key}"));
    }
    fn add_project(&mut self) {
        self.log.push("add-project".into());
    }
    fn check_access(&mut self) {
        self.log.push("check-access".into());
    }
    fn search_authors(&mut self, query: String) {
        self.log.push(format!("authors:{query}"));
    }
    fn search_labels(&mut self, query: String) {
        self.log.push(format!("labels:{query}"));
    }
    fn save_view(&mut self, label: String, _filters: Filters) {
        self.log.push(format!("save:{label}"));
    }
    fn delete_view(&mut self, id: String) {
        self.log.push(format!("delete:{id}"));
    }
}

#[test]
fn fixture_lists_groups_and_scoped_rows() {
    let screen = Screen::new(load_fixture());
    let groups = screen.groups();
    assert_eq!(
        groups.iter().map(|g| g.key).collect::<Vec<_>>(),
        vec!["reviewRequested", "authored", "others"]
    );
    assert_eq!(groups[0].rows[0].number, 12);
    assert_eq!(
        groups[0].rows[0].labels[0].color.as_deref(),
        Some("#0e8a16")
    );
    assert_eq!(groups[0].label, "Review requested");
}

#[test]
fn filters_and_text_search_narrow_without_dropping_scope() {
    let mut screen = Screen::new(load_fixture());
    screen.filters.state = "open".into();
    assert_eq!(
        screen.groups().iter().map(|g| g.rows.len()).sum::<usize>(),
        2
    );
    screen.filters.draft = "hide".into();
    assert_eq!(screen.groups()[0].rows[0].number, 12);
    screen.set_filters(Filters {
        checks: "failing".into(),
        review: "changes-requested".into(),
        ..Filters::default()
    });
    assert_eq!(screen.visible_rows()[0].number, 9);
    screen.clear_filters();
    screen.set_query("#4");
    assert_eq!(screen.visible_rows()[0].number, 4);
    screen.set_query("label:bug");
    assert_eq!(screen.visible_rows()[0].number, 9);
    screen.set_filters(Filters {
        labels: vec!["feature".into()],
        ..Filters::default()
    });
    assert!(screen.groups()[0].rows.is_empty());
    screen.clear_search();
    assert_eq!(screen.groups()[0].rows[0].number, 12);
}

#[test]
fn facets_and_choices_rank_and_keep_hosted_author() {
    let screen = Screen::new(load_fixture());
    let authors = screen.author_facets();
    assert_eq!(authors[0].actor.login, "carol");
    assert_eq!(authors[0].merged_count, 1);
    assert_eq!(
        collect_label_facets(&screen.fixture.entries, "all")[0]
            .label
            .name,
        "bug"
    );
    let hosted = vec![Actor {
        login: "dave".into(),
        name: None,
        avatar_url: None,
    }];
    let choices = author_choices(&authors, &hosted, "da");
    assert_eq!(choices.len(), 1);
    assert_eq!(choices[0].count, 0);
}

#[test]
fn label_color_is_normalized_or_none() {
    assert_eq!(
        pull_request_label_color(Some(" #ABCdef ")).as_deref(),
        Some("#abcdef")
    );
    assert_eq!(pull_request_label_color(Some("#fff")), None);
    assert_eq!(pull_request_label_color(Some("not-a-color")), None);
    assert_eq!(pull_request_label_color(None), None);
}

#[test]
fn saved_views_and_clear_restore_filters() {
    let mut screen = Screen::new(load_fixture());
    screen.apply_view("view-mine");
    assert_eq!(screen.filters.involvement, "review-requested");
    assert_eq!(screen.filters.state, "open");
    screen.set_filters(Filters::default());
    assert!(screen.active_view.is_none());
    screen.apply_view("view-mine");
    screen.clear_filters();
    assert_eq!(screen.filters.involvement, "");
}

#[test]
fn loading_disconnected_no_permission_no_projects_and_failed_states() {
    for (connection, can_read, has_projects, expected) in [
        ("loading", true, true, Availability::Loading),
        ("disconnected", true, true, Availability::Disconnected),
        ("ready", false, true, Availability::NoPermission),
        ("ready", true, false, Availability::Empty),
    ] {
        let mut fixture = load_fixture();
        fixture.connection = connection.into();
        fixture.can_read = can_read;
        fixture.has_projects = has_projects;
        let screen = Screen::new(fixture);
        assert_eq!(screen.availability(), expected);
    }
    let mut screen = Screen::new(load_fixture());
    assert_eq!(screen.availability(), Availability::Ready);
    screen.fail_refresh("network down");
    assert_eq!(screen.availability(), Availability::Ready);
    assert_eq!(screen.held_error.as_deref(), Some("network down"));
    let mut empty = Screen::new(load_fixture());
    empty.fixture.entries.clear();
    empty.fixture.connection = "failed".into();
    assert!(matches!(empty.availability(), Availability::Failed(_)));
}

#[test]
fn empty_copy_distinguishes_filtered_and_unfiltered() {
    let mut screen = Screen::new(load_fixture());
    screen.fixture.entries.clear();
    assert_eq!(screen.empty_copy().unwrap().0, "No open pull requests");
    screen.set_query("abc");
    assert_eq!(
        screen.empty_copy().unwrap().0,
        "No pull requests match these filters"
    );
}

#[test]
fn repository_access_and_scoped_error_take_priority() {
    let mut fixture = load_fixture();
    fixture.errors.push(ProjectError {
        environment_id: "env-1".into(),
        project_id: "project-1".into(),
        project_title: "Example Project".into(),
        repository: None,
        reason: "repository-not-authorized".into(),
        message: String::new(),
    });
    let mut screen = Screen::new(fixture);
    screen.filters.project = "project-1".into();
    assert_eq!(
        screen.list_state(),
        ListState::RepositoryAccessRequired {
            repository: "Example Project".into()
        }
    );
    screen.filters.project = "project-2".into();
    assert_eq!(
        screen.list_state(),
        ListState::ScopedError("Rate limited".into())
    );
}

#[test]
fn pagination_dedupes_by_surface_and_keeps_last_rows_on_failure() {
    let mut screen = Screen::new(load_fixture());
    screen.fixture.cursors = Cursors {
        next: Some("c2".into()),
        loaded: 3,
        total: 4,
    };
    let mut calls = Calls::default();
    screen.load_more(&mut calls);
    assert_eq!(calls.log, vec!["more:c2"]);
    assert_eq!(screen.footer(), Some("Loading more"));
    let mut page = screen.fixture.entries[0].clone();
    page.title = "Renamed".into();
    let mut fresh = screen.fixture.entries[2].clone();
    fresh.id = "pr-4".into();
    fresh.number = 15;
    screen.apply_page(vec![page, fresh], None);
    assert_eq!(screen.fixture.entries.len(), 4);
    assert_eq!(screen.fixture.entries[0].title, "Renamed");
    assert_eq!(screen.footer(), Some("All pull requests loaded"));
    screen.refresh(&mut calls);
    assert_eq!(screen.footer(), Some("Updating pull requests"));
    screen.fail_refresh("timeout");
    assert_eq!(screen.fixture.entries.len(), 4);
    assert_eq!(screen.held.len(), 4);
}

#[test]
fn merge_delta_updates_and_appends() {
    let mut screen = Screen::new(load_fixture());
    let mut update = screen.fixture.entries[0].clone();
    update.state = "closed".into();
    let mut added = update.clone();
    added.id = "pr-5".into();
    added.number = 16;
    screen.merge_delta(vec![update, added]);
    assert_eq!(screen.fixture.entries.len(), 4);
    assert_eq!(screen.fixture.entries[0].state, "closed");
}

#[test]
fn long_list_only_draws_visible_window() {
    let mut fixture = load_fixture();
    let base = fixture.entries[0].clone();
    for n in 0..2000u64 {
        let mut entry = base.clone();
        entry.id = format!("pr-{n}");
        entry.number = 1000 + n;
        fixture.entries.push(entry);
    }
    let screen = Screen::new(fixture);
    assert_eq!(screen.visible_rows().len(), FIRST_PAGE);
}

#[test]
fn strings_match_web_sources() {
    let checks = [
        (
            "SEARCH_PLACEHOLDER",
            "PullRequestsPage.tsx",
            "Search pull requests, or label:bug",
        ),
        (
            "LOADING_PULL_REQUESTS",
            "PullRequestsPage.tsx",
            "Loading pull requests…",
        ),
        (
            "NO_OPEN_PULL_REQUESTS",
            "PullRequestListEmptyState.tsx",
            "No open pull requests",
        ),
        (
            "CLEAR_ALL_FILTERS",
            "PullRequestListEmptyState.tsx",
            "Clear all filters",
        ),
        (
            "REVIEW_REQUESTED",
            "pullRequestList.logic.ts",
            "Review requested",
        ),
        ("DRAFTS_ONLY", "PullRequestListFilters.tsx", "Drafts only"),
        (
            "CHANGES_REQUESTED",
            "PullRequestListFilters.tsx",
            "Changes requested",
        ),
        (
            "REPOSITORY_ACCESS_REQUIRED",
            "PullRequestListEmptyState.tsx",
            "Repository access required",
        ),
    ];
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../../apps/web/src/components/pullRequest");
    if !root.join("pullRequestList.logic.ts").exists() {
        return;
    }
    for (name, file, text) in checks {
        let source = std::fs::read_to_string(root.join(file)).unwrap();
        assert!(source.contains(text), "{name} no longer matches {file}");
    }
}
