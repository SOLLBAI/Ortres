use core::prelude::v1::test;

use super::*;
use std::cell::RefCell;
use std::collections::HashMap;

fn actor(login: &str, name: Option<&str>) -> Actor {
    Actor {
        login: login.into(),
        name: name.map(str::to_owned),
    }
}
fn label(name: &str, color: Option<&str>) -> Label {
    Label {
        name: name.into(),
        color: color.map(str::to_owned),
    }
}
fn project() -> Project {
    Project {
        id: "project-demo".into(),
        environment_id: "env-demo".into(),
        title: "Demo Project".into(),
        is_scratch: false,
    }
}
fn open_entry() -> IssueEntry {
    IssueEntry {
        environment_id: "env-demo".into(),
        project_id: "project-demo".into(),
        project_title: "Demo Project".into(),
        tracker: "github".into(),
        provider_name: "GitHub".into(),
        host: "github.example.test".into(),
        scope: "demo/repo".into(),
        key: "12".into(),
        display_key: "#12".into(),
        title: "Demo issue: list filters".into(),
        state: IssueState::Open,
        url: "https://github.example.test/demo/repo/issues/12".into(),
        author: Some(actor("demo-owner", Some("Demo Owner"))),
        assignees: vec![actor("demo-reviewer", Some("Demo Reviewer"))],
        mentions: vec!["demo-viewer".into()],
        labels: vec![label("bug", Some("d73a4a")), label("docs", Some("0075ca"))],
        comment_count: 2,
        updated_at: "2026-12-30T10:00:00Z".into(),
        created_at: "2026-12-29T09:00:00Z".into(),
    }
}
fn closed_entry() -> IssueEntry {
    let mut entry = open_entry();
    entry.key = "9".into();
    entry.display_key = "#9".into();
    entry.title = "Demo issue: closed item".into();
    entry.state = IssueState::Closed;
    entry.author = Some(actor("demo-viewer", Some("Demo Viewer")));
    entry.assignees.clear();
    entry.mentions.clear();
    entry.labels = vec![label("docs", Some("0075ca"))];
    entry.comment_count = 0;
    entry.updated_at = "2026-12-28T10:00:00Z".into();
    entry.created_at = "2026-12-27T09:00:00Z".into();
    entry
}
fn tracker() -> TrackerSummary {
    TrackerSummary {
        tracker: "github".into(),
        provider_name: "GitHub".into(),
        host: "github.example.test".into(),
        configured: true,
        detail: None,
        project_count: 1,
    }
}
fn recorded_data() -> ReadyData {
    ReadyData {
        entries: vec![open_entry(), closed_entry()],
        trackers: vec![tracker()],
        errors: Vec::new(),
        more: Vec::new(),
        error: None,
        next_page_failed: None,
        loading_more: None,
        refreshing: false,
        answers_pending: false,
        from_snapshot: false,
        new_updates: 0,
        candidates: Candidates {
            pending: false,
            error: None,
            truncated: false,
            labels: vec![label("bug", Some("d73a4a")), label("docs", Some("0075ca"))],
            assignees: vec![
                actor("demo-owner", Some("Demo Owner")),
                actor("demo-reviewer", Some("Demo Reviewer")),
            ],
        },
    }
}
fn ready() -> ScreenState {
    let mut state = ScreenState::ready(
        Search::default(),
        vec![EnvironmentInfo {
            id: "env-demo".into(),
            label: "Demo".into(),
        }],
        vec![project()],
        Some("demo-viewer"),
        recorded_data(),
    );
    state.candidate_scopes = vec![CandidateScope {
        environment_id: "env-demo".into(),
        tracker: "github".into(),
        host: "github.example.test".into(),
        scope: "demo/repo".into(),
    }];
    state
}
fn search(query: Option<&str>, status: IssueListState, who: Involvement) -> Search {
    Search {
        q: query.map(str::to_owned),
        status,
        who,
        ..Search::default()
    }
}
fn all_rows(view: &ScreenView) -> Vec<&RowModel> {
    view.items
        .iter()
        .filter_map(|item| {
            if let ListItem::Row(row) = &item.item {
                Some(row)
            } else {
                None
            }
        })
        .collect()
}

#[test]
fn every_string_is_verbatim_from_the_web_sources() {
    let page = include_str!("../../../../../../../apps/web/src/components/issue/IssuesPage.tsx");
    let pickers = include_str!(
        "../../../../../../../apps/web/src/components/issue/IssueListFilterPickers.tsx"
    );
    let assigned =
        include_str!("../../../../../../../apps/web/src/components/issue/AssignedToFilter.tsx");
    let detail =
        include_str!("../../../../../../../apps/web/src/components/issue/IssueDetailPanel.tsx");
    let page_vox = [
        s::OPEN,
        s::CLOSED,
        s::ALL,
        s::EVERYONE,
        s::OPENED_BY_ME,
        s::MENTIONING_ME,
        s::RECENTLY_UPDATED,
        s::NEWEST,
        s::UNAVAILABLE,
        s::NEXT_PAGE_FAILED,
        s::ISSUES_UNAVAILABLE,
        s::ISSUES_UNAVAILABLE_DETAIL,
        s::EVERY_PROJECT_HIDDEN,
        s::SHOW_ALL_PROJECTS,
        s::NO_TRACKERS,
        s::NO_TRACKERS_DETAIL,
        s::RETRY,
        s::TRACKER_CANNOT_BE_READ,
        s::NOTHING_MATCHES,
        s::NO_ISSUES_MATCH_FILTERS,
        s::NO_OPEN_ISSUES,
        s::LOADING,
        s::LOAD_MORE,
        s::ISSUES_BREADCRUMB,
        s::ALL_WORK_BREADCRUMB,
        s::ALL_WORK_TITLE,
        s::SELECT_ISSUE_FIRST,
        s::SEARCH_ISSUES,
        s::SEARCH_ALL_WORK,
        s::SORT_ISSUES,
        s::SORT,
        s::FILTER_BY_TRACKER,
        s::REFRESH_ISSUES,
        s::REFRESH_ALL_WORK,
    ];
    for value in page_vox {
        assert!(page.contains(value), "missing from IssuesPage.tsx: {value}");
    }
    let picker_vox = [
        s::FILTERS,
        s::STATE,
        s::INVOLVEMENT,
        s::PROJECTS,
        s::ALL_PROJECTS,
        s::LABELS,
        s::ANY,
        s::SEARCH_PROJECTS,
        s::SHOW_ALL,
        s::NO_MATCHING_PROJECTS,
        s::SEARCH_LABELS,
        s::NO_LABELS_FOUND,
        s::LABELS_COULD_NOT_BE_READ,
        s::MORE_LABELS,
    ];
    for value in picker_vox {
        assert!(
            pickers.contains(value),
            "missing from IssueListFilterPickers.tsx: {value}"
        );
    }
    let assigned_vox = [
        s::ME,
        s::ALL,
        s::SEARCH_PEOPLE,
        s::PEOPLE_COULD_NOT_BE_READ,
        s::MORE_PEOPLE,
    ];
    for value in assigned_vox {
        assert!(
            assigned.contains(value),
            "missing from AssignedToFilter.tsx: {value}"
        );
    }
    assert!(detail.contains(s::START_THREAD), "missing START_THREAD");
    for template in [
        "{hidden} hidden",
        "{count, plural, one {{count} label} other {{count} labels}}",
        "{count, plural, one {{count} project} other {{count} projects}}",
        "{count, plural, one {# new update} other {# new updates}}",
        "Assigned to: {who}",
        "{error.projectTitle}: {error.message}",
        "Showing the issues that loaded.",
    ] {
        assert!(
            page.contains(template) || pickers.contains(template) || assigned.contains(template),
            "missing template: {template}"
        );
    }
    assert_eq!(s::hidden_count(2), "2 hidden");
    assert_eq!(s::label_count(1), "1 label");
    assert_eq!(s::label_count(2), "2 labels");
    assert_eq!(s::project_count(1), "1 project");
    assert_eq!(s::new_updates(1), "# new update");
    assert_eq!(s::new_updates(2), "# new updates");
    assert_eq!(s::assigned_to("me"), "Assigned to: me");
    assert_eq!(
        s::provider_host("GitHub", "github.example.test"),
        "GitHub · github.example.test"
    );
    assert_eq!(s::row_error("Demo", "failed"), "Demo: failed");
    assert_eq!(
        s::showing_loaded("offline"),
        "offline Showing the issues that loaded."
    );
}

#[test]
fn recorded_fixture_has_no_secrets_or_real_paths() {
    let raw = include_str!("fixture.json");
    for forbidden in [
        "sk-", "ghp_", "Bearer ", "password", "secret", "C:\\\\", "/home/", "/Users/", "token=",
    ] {
        assert!(
            !raw.to_lowercase().contains(&forbidden.to_lowercase()),
            "fixture contains {forbidden}"
        );
    }
    for value in [
        "\"viewer\": \"demo-viewer\"",
        "\"displayKey\": \"#12\"",
        "\"host\": \"github.example.test\"",
        "\"providerName\": \"GitHub\"",
    ] {
        assert!(raw.contains(value), "fixture missing {value}");
    }
    let data = recorded_data();
    assert_eq!(data.entries.len(), 2);
    assert_eq!(data.entries[0].labels.len(), 2);
    assert_eq!(data.trackers.len(), 1);
    assert_eq!(ready().candidate_scopes.len(), 1);
}

#[test]
fn url_search_parsing_and_bounds_match_issues_search_logic() {
    let empty = issues_search_from_url(&RawSearch::default());
    assert_eq!(empty.status, IssueListState::Open);
    assert_eq!(empty.who, Involvement::All);
    assert!(!empty.kinds_all);
    assert_eq!(empty.order, None);
    assert_eq!(bounded_text(Some("  hi  ")), Some("hi".into()));
    assert_eq!(bounded_text(Some("   ")), None);
    assert_eq!(
        bounded_text(Some(&"x".repeat(300)))
            .unwrap()
            .chars()
            .count(),
        200
    );
    let all = issues_search_from_url(&RawSearch {
        kinds: Some("all".into()),
        who: Some("mentioned".into()),
        status: Some("closed".into()),
        ..RawSearch::default()
    });
    assert!(all.kinds_all);
    assert_eq!(all.who, Involvement::All, "PRs only narrow by authored");
    let all_authored = issues_search_from_url(&RawSearch {
        kinds: Some("all".into()),
        who: Some("authored".into()),
        ..RawSearch::default()
    });
    assert_eq!(all_authored.who, Involvement::Authored);
    let assigned = issues_search_from_url(&RawSearch {
        who: Some("assigned".into()),
        status: Some("all".into()),
        order: Some("created".into()),
        environment_id: Some(" env ".into()),
        project_id: Some("p".into()),
        label: vec!["bug".into()],
        hide_projects: vec![
            (Some("env".into()), Some("p".into())),
            (Some("env".into()), None),
        ],
        ..RawSearch::default()
    });
    assert_eq!(assigned.status, IssueListState::All);
    assert_eq!(assigned.who, Involvement::Assigned);
    assert_eq!(assigned.order, Some(Sort::Created));
    assert_eq!(assigned.environment_id.as_deref(), Some("env"));
    assert_eq!(assigned.labels, vec!["bug"]);
    assert_eq!(assigned.hide_projects, vec![("env".into(), "p".into())]);
    assert_eq!(
        labels_from(&vec!["x".into(); 25]).unwrap().len(),
        MAX_LABELS
    );
    assert!(labels_from(&[" ".into()]).is_none());
    let remembered = search(None, IssueListState::Open, Involvement::Assigned).remembered();
    assert_eq!(
        remembered.0,
        Involvement::All,
        "assigned-to-me is never remembered"
    );
    let mut changed = Search {
        assignee: Some("demo-reviewer".into()),
        ..Search::default()
    };
    assert_eq!(changed.remembered().0, Involvement::All);
    changed.assignee = None;
    for _ in 0..25 {
        changed.labels.push("l".into());
    }
    assert_eq!(
        changed.remembered().5.len(),
        25,
        "remembered clone keeps the search, URL parser bounds labels"
    );
}

#[test]
fn projects_targets_and_scoping_follow_issues_search_logic() {
    let mut labels = HashMap::new();
    labels.insert("env-demo".to_owned(), "Demo".to_owned());
    let projects = vec![
        project(),
        Project {
            id: "project-2".into(),
            environment_id: "env-demo".into(),
            title: "Second".into(),
            is_scratch: false,
        },
        Project {
            id: "scratch".into(),
            environment_id: "env-demo".into(),
            title: "Scratch".into(),
            is_scratch: true,
        },
        Project {
            id: "other".into(),
            environment_id: "env-other".into(),
            title: "Other".into(),
            is_scratch: false,
        },
    ];
    let choices = issue_filter_projects(&projects, &labels);
    assert_eq!(choices.len(), 4, "one choice per project; scratch stays");
    assert_eq!(choices[0].environment_label.as_deref(), Some("Demo"));
    let keys = issue_project_keys(&[("env-demo".into(), "project-demo".into())]);
    assert!(
        keys.iter()
            .any(|key| key == "[\"env-demo\",\"project-demo\"]")
    );
    let input = IssueListInput {
        state: IssueListState::Open,
        who: Involvement::All,
        labels: Vec::new(),
        assignee: None,
        host: None,
        q: None,
        sort: Sort::Updated,
        exclude_project_ids: Vec::new(),
        project_id: None,
    };
    let hidden = vec![
        ("env-demo".into(), "project-demo".into()),
        ("env-demo".into(), "project-2".into()),
        ("env-demo".into(), "scratch".into()),
    ];
    let envs = vec!["env-demo".into(), "env-other".into()];
    let targets = issue_list_targets(
        &envs,
        &projects,
        &hidden,
        &input,
        &IssueListScope {
            environment_id: None,
            project_id: None,
        },
    );
    assert_eq!(targets.len(), 1, "all projects hidden on env-demo skips it");
    assert_eq!(targets[0].environment_id, "env-other");
    let partial = vec![("env-demo".into(), "project-demo".into())];
    let targets = issue_list_targets(
        &envs,
        &projects,
        &partial,
        &input,
        &IssueListScope {
            environment_id: None,
            project_id: None,
        },
    );
    assert_eq!(targets.len(), 2);
    assert_eq!(targets[0].input.exclude_project_ids, vec!["project-demo"]);
    assert!(targets[1].input.exclude_project_ids.is_empty());
    let fallback = issue_list_targets(
        &envs,
        &[],
        &[("env-other".into(), "gone".into())],
        &input,
        &IssueListScope {
            environment_id: None,
            project_id: None,
        },
    );
    assert_eq!(
        fallback[1].input.exclude_project_ids,
        vec!["gone"],
        "saved hidden pair still leaves out before projects load"
    );
    let scoped = issue_list_targets(
        &envs,
        &projects,
        &[],
        &input,
        &IssueListScope {
            environment_id: Some("env-demo".into()),
            project_id: Some("project-demo".into()),
        },
    );
    assert_eq!(scoped.len(), 1);
    assert_eq!(scoped[0].environment_id, "env-demo");
    assert_eq!(scoped[0].input.project_id.as_deref(), Some("project-demo"));
    let unknown_scope = issue_list_targets(
        &envs,
        &projects,
        &[],
        &input,
        &IssueListScope {
            environment_id: Some("env-other".into()),
            project_id: Some("project-demo".into()),
        },
    );
    assert_eq!(unknown_scope.len(), 2, "unknown pair is not a scope");
    assert!(
        issue_list_targets(
            &envs,
            &projects,
            &[],
            &input,
            &IssueListScope {
                environment_id: Some("env-demo".into()),
                project_id: None
            }
        )
        .len()
            == 2,
        "only a known project narrows the read"
    );
    assert_eq!(
        resolve_project_scope(Some("project-demo"), &projects, true).as_deref(),
        Some("project-demo")
    );
    assert_eq!(resolve_project_scope(Some("gone"), &projects, true), None);
    assert_eq!(
        resolve_project_scope(Some("gone"), &projects, false).as_deref(),
        Some("gone")
    );
    assert_eq!(
        find_scoped_project(&projects, Some("env-demo"), Some("project-demo"))
            .unwrap()
            .title,
        "Demo Project"
    );
    assert!(find_scoped_project(&projects, None, Some("project-demo")).is_some());
    assert!(find_scoped_project(&[] as &[Project], None, Some("project-demo")).is_none());
    let env_ids = resolve_query_environment_ids(&envs, &projects, Some(&projects[0]), None, true);
    assert_eq!(env_ids, vec!["env-demo"]);
    let env_ids = resolve_query_environment_ids(&envs, &projects, None, Some("project-demo"), true);
    assert_eq!(env_ids, vec!["env-demo"]);
    let known: HashSet<&str> = ["env-demo"].into_iter().collect();
    assert_eq!(
        resolve_selected_environment_id(None, &known, Some("fallback")),
        Some("fallback")
    );
    assert_eq!(
        resolve_selected_environment_id(Some("env-demo"), &known, Some("fallback")),
        Some("env-demo")
    );
    assert_eq!(
        resolve_selected_environment_id(Some("gone"), &known, Some("fallback")),
        Some("fallback")
    );
}

#[test]
fn filtering_grouping_keys_and_order_copy_the_list_rules() {
    let open = open_entry();
    let state = ready();
    assert_eq!(
        issue_entry_key(&open),
        "project-demo\u{0}github.example.test\u{0}demo/repo\u{0}12"
    );
    assert_eq!(
        issue_tracker_key("github", "GitHub.Example.Test"),
        "github github.example.test"
    );
    let all = IssueListInput {
        state: IssueListState::All,
        who: Involvement::All,
        labels: Vec::new(),
        assignee: None,
        host: None,
        q: None,
        sort: Sort::Updated,
        exclude_project_ids: Vec::new(),
        project_id: None,
    };
    let rows = filter_issues(&state.data().unwrap().entries, &all, Some("demo-viewer"));
    assert_eq!(
        rows.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(),
        vec!["12", "9"]
    );
    let created = filter_issues(
        &state.data().unwrap().entries,
        &IssueListInput {
            sort: Sort::Created,
            ..all.clone()
        },
        Some("demo-viewer"),
    );
    assert_eq!(created[0].key, "12");
    let open_only = filter_issues(
        &state.data().unwrap().entries,
        &IssueListInput {
            state: IssueListState::Open,
            ..all.clone()
        },
        None,
    );
    assert_eq!(open_only.len(), 1);
    assert_eq!(open_only[0].state, IssueState::Open);
    assert_eq!(
        filter_issues(
            &state.data().unwrap().entries,
            &IssueListInput {
                who: Involvement::Authored,
                ..all.clone()
            },
            Some("demo-viewer")
        )
        .iter()
        .map(|r| r.key.as_str())
        .collect::<Vec<_>>(),
        vec!["9"]
    );
    assert_eq!(
        filter_issues(
            &state.data().unwrap().entries,
            &IssueListInput {
                who: Involvement::Assigned,
                ..all.clone()
            },
            Some("demo-viewer")
        )
        .len(),
        0
    );
    assert_eq!(
        filter_issues(
            &state.data().unwrap().entries,
            &IssueListInput {
                who: Involvement::Assigned,
                ..all.clone()
            },
            Some("demo-reviewer")
        )[0]
        .key,
        "12"
    );
    assert_eq!(
        filter_issues(
            &state.data().unwrap().entries,
            &IssueListInput {
                who: Involvement::Mentioned,
                ..all.clone()
            },
            Some("demo-viewer")
        )[0]
        .key,
        "12"
    );
    assert_eq!(
        filter_issues(
            &state.data().unwrap().entries,
            &IssueListInput {
                labels: vec!["BUG".into()],
                ..all.clone()
            },
            None
        )
        .len(),
        1
    );
    assert_eq!(
        filter_issues(
            &state.data().unwrap().entries,
            &IssueListInput {
                labels: vec!["bug".into(), "docs".into()],
                ..all.clone()
            },
            None
        )[0]
        .key,
        "12"
    );
    assert_eq!(
        filter_issues(
            &state.data().unwrap().entries,
            &IssueListInput {
                assignee: Some("demo-reviewer".into()),
                ..all.clone()
            },
            None
        )[0]
        .key,
        "12"
    );
    assert_eq!(
        filter_issues(
            &state.data().unwrap().entries,
            &IssueListInput {
                host: Some("GITHUB.EXAMPLE.TEST".into()),
                ..all.clone()
            },
            None
        )
        .len(),
        2
    );
    assert_eq!(
        filter_issues(
            &state.data().unwrap().entries,
            &IssueListInput {
                host: Some("other".into()),
                ..all.clone()
            },
            None
        )
        .len(),
        0
    );
    assert_eq!(
        filter_issues(
            &state.data().unwrap().entries,
            &IssueListInput {
                q: Some("#12".into()),
                ..all.clone()
            },
            None
        )[0]
        .key,
        "12"
    );
    assert_eq!(
        filter_issues(
            &state.data().unwrap().entries,
            &IssueListInput {
                q: Some("demo-owner".into()),
                ..all.clone()
            },
            None
        )[0]
        .key,
        "12"
    );
    assert_eq!(
        filter_issues(
            &state.data().unwrap().entries,
            &IssueListInput {
                q: Some("nothing".into()),
                ..all.clone()
            },
            None
        )
        .len(),
        0
    );
    assert!(matches_choice("", &[None, Some("x")]));
    assert!(matches_choice("dem", &[Some("Demo Project")]));
    assert!(!matches_choice("zzz", &[Some("Demo Project")]));
    let colors = vec![
        label("bug", Some("d73a4a")),
        label("docs", Some("0075ca")),
        label("feature", None),
    ];
    let visible = visible_choices(&["selected-first".into()], &colors, "o");
    assert_eq!(visible[0].name, "selected-first", "chosen labels lead");
    assert!(visible.iter().any(|l| l.name == "docs"));
    assert!(!visible.iter().any(|l| l.name == "bug"));
    let many: Vec<Label> = (0..40).map(|i| label(&format!("l{i}"), None)).collect();
    assert_eq!(visible_choices(&[], &many, "").len(), VISIBLE_CHOICES);
    let people = visible_people(
        Some("Demo-Reviewer"),
        &[
            actor("demo-viewer", None),
            actor("demo-owner", None),
            actor("demo-viewer", None),
        ],
        &[actor("demo-owner", None)],
        "",
    );
    assert_eq!(
        people.first().unwrap().login,
        "demo-owner",
        "sorted by login"
    );
    assert_eq!(
        people.len(),
        3,
        "selected, listed and known dedupe by lowercase login"
    );
    assert_eq!(visible_people(None, &[], &[], "demo").len(), 0);
}

#[test]
fn loading_empty_failed_denied_disconnected_and_unsupported_states() {
    let loading = ScreenState::loading();
    let view_loading = super::view(&loading, &Theme::dark(), 600.0, 0);
    assert!(view_loading.loading && view_loading.ghost_rows == 6 && view_loading.items.is_empty());
    let mut unsupported = ready();
    unsupported.issues_supported = false;
    let view_u = super::view(&unsupported, &Theme::dark(), 600.0, 0);
    assert!(view_u.unsupported && view_u.items.is_empty());
    let mut denied = ready();
    denied.connection = Connection::Denied;
    let view_d = super::view(&denied, &Theme::dark(), 600.0, 0);
    assert!(view_d.no_permission && view_d.items.is_empty());
    assert!(!denied.can_read());
    assert!(view_d.toolbar.refresh.disabled);
    assert!(visible_toolbar_buttons(&denied).iter().all(|b| b.disabled));
    let mut disconnected = ready();
    disconnected.connection = Connection::Disconnected("Connection lost".into());
    let view_x = super::view(&disconnected, &Theme::dark(), 600.0, 0);
    assert_eq!(view_x.disconnected.as_deref(), Some("Connection lost"));
    assert!(view_x.items.is_empty() && !disconnected.can_read());
    let mut failed = ScreenState::loading();
    failed.load = LoadState::Failed("Could not read issues.".into());
    let view_f = super::view(&failed, &Theme::dark(), 600.0, 0);
    assert_eq!(view_f.failure.as_deref(), Some("Could not read issues."));
    assert!(view_f.retry.is_some() && view_f.items.is_empty());
    let mut errored = ready();
    errored.data_mut().unwrap().error = Some("Some trackers failed.".into());
    let view_e = super::view(&errored, &Theme::dark(), 600.0, 0);
    assert_eq!(
        view_e.notice.as_deref(),
        Some("Some trackers failed. Showing the issues that loaded.")
    );
    assert!(view_e.retry.is_some());
    assert!(
        !view_e.items.is_empty(),
        "loaded rows stay beside the notice"
    );
    let mut hidden = ready();
    hidden.search.hide_projects = vec![("env-demo".into(), "project-demo".into())];
    let view_h = super::view(&hidden, &Theme::dark(), 600.0, 0);
    assert!(view_h.every_project_hidden && view_h.items.is_empty());
    let mut no_trackers = ready();
    no_trackers.data_mut().unwrap().trackers.clear();
    let view_n = super::view(&no_trackers, &Theme::dark(), 600.0, 0);
    assert!(view_n.no_trackers && view_n.items.is_empty());
    let mut unconfigured = ready();
    let tracker = &mut unconfigured.data_mut().unwrap().trackers[0];
    tracker.configured = false;
    tracker.detail = None;
    let view_unc = super::view(&unconfigured, &Theme::dark(), 600.0, 0);
    assert!(view_unc.items.iter().any(|item| matches!(&item.item, ListItem::Header { detail: Some(d), .. } if d == s::TRACKER_CANNOT_BE_READ)));
}

#[test]
fn grouped_rows_show_headers_counts_and_empty_group_copy() {
    let state = ready();
    let view_open = super::view(&state, &Theme::dark(), 600.0, 0);
    assert!(
        matches!(&view_open.items[0].item, ListItem::Header { provider, host: Some(host), scope_label, .. } if provider == "GitHub" && host == "github.example.test" && scope_label == "1 project")
    );
    assert_eq!(all_rows(&view_open).len(), 1);
    let row = all_rows(&view_open)[0];
    assert_eq!(row.display_key, "#12");
    assert_eq!(row.comment_count, 2);
    assert_eq!(row.author.as_ref().unwrap().login, "demo-owner");
    assert_eq!(row.assignees.len(), 1);
    assert_eq!(row.labels.len(), 2);
    assert!(row.tracker.is_none(), "one tracker needs no tracker glyph");
    assert!(row.scope.is_none(), "one scope needs no scope suffix");
    assert!(
        row.environment_label.is_none(),
        "one environment needs no server label"
    );
    assert_eq!(row.start_thread_label, s::START_THREAD);
    let mut all = state.clone();
    all.search.status = IssueListState::All;
    let view_all = super::view(&all, &Theme::dark(), 600.0, 0);
    let rows = all_rows(&view_all);
    assert_eq!(
        rows.iter().map(|r| r.key.as_str()).collect::<Vec<_>>(),
        vec![
            "project-demo\u{0}github.example.test\u{0}demo/repo\u{0}12",
            "project-demo\u{0}github.example.test\u{0}demo/repo\u{0}9"
        ]
    );
    assert_eq!(rows[1].state, IssueState::Closed);
    let mut missing = state.clone();
    missing.search.q = Some("no-such-issue".into());
    let view_missing = super::view(&missing, &Theme::dark(), 600.0, 0);
    assert!(view_missing.items.iter().any(
        |item| matches!(item.item, ListItem::EmptyGroup { text } if text == s::NOTHING_MATCHES)
    ));
    let mut no_filter = state.clone();
    no_filter.search.status = IssueListState::Closed;
    no_filter.search.labels = vec!["bug".into()];
    let view_nf = super::view(&no_filter, &Theme::dark(), 600.0, 0);
    assert!(view_nf.items.iter().any(|item| matches!(item.item, ListItem::EmptyGroup { text } if text == s::NO_ISSUES_MATCH_FILTERS)));
    let mut errored = state.clone();
    errored.data_mut().unwrap().errors.push(IssueListError {
        environment_id: "env-demo".into(),
        project_title: "Demo Project".into(),
        message: "rate limited".into(),
        tracker: "github".into(),
        host: "github.example.test".into(),
    });
    let view_err = super::view(&errored, &Theme::dark(), 600.0, 0);
    assert!(view_err.items.iter().any(|item| matches!(&item.item, ListItem::Error { text } if text == "Demo Project: rate limited")));
    let mut more = state.clone();
    more.data_mut().unwrap().more = vec![("env-demo".into(), "github.example.test".into())];
    let view_more = super::view(&more, &Theme::dark(), 600.0, 0);
    assert!(view_more.items.iter().any(|item| matches!(&item.item, ListItem::LoadMore { label, disabled: false, .. } if *label == s::LOAD_MORE)));
    more.data_mut().unwrap().loading_more = Some(("env-demo".into(), "github.example.test".into()));
    assert!(super::view(&more, &Theme::dark(), 600.0, 0).items.iter().any(|item| matches!(&item.item, ListItem::LoadMore { label, disabled: true, .. } if *label == s::LOADING)));
    more.data_mut().unwrap().loading_more = None;
    more.data_mut().unwrap().next_page_failed = Some("failed".into());
    let view_retry = super::view(&more, &Theme::dark(), 600.0, 0);
    assert_eq!(view_retry.next_page_failure, Some(s::NEXT_PAGE_FAILED));
    assert!(
        view_retry.items.iter().any(
            |item| matches!(&item.item, ListItem::LoadMore { label, .. } if *label == s::RETRY)
        )
    );
}

#[test]
fn toolbar_and_filter_menus_expose_every_web_control() {
    let mut state = ready();
    state.search.who = Involvement::Assigned;
    state.search.labels = vec!["bug".into()];
    let view = super::view(&state, &Theme::dark(), 600.0, 0);
    assert_eq!(view.toolbar.breadcrumb, s::ISSUES_BREADCRUMB);
    assert_eq!(view.toolbar.title, s::ALL_WORK_TITLE);
    assert_eq!(view.toolbar.search.label, s::SEARCH_ISSUES);
    assert_eq!(view.toolbar.assigned.label, "Assigned to: me");
    assert_eq!(
        view.toolbar.filter_count, 1,
        "assigned-to-me is on the button, not the menu count"
    );
    assert_eq!(
        view.toolbar.sort.aria_label.as_deref(),
        Some(s::SORT_ISSUES)
    );
    assert_eq!(view.toolbar.sort.label, s::SORT);
    assert_eq!(view.toolbar.filters.label, s::FILTERS);
    assert!(
        view.toolbar.tracker.is_none(),
        "one tracker host hides the tracker filter"
    );
    assert_eq!(view.toolbar.filters.aria_label.as_deref(), Some(s::FILTERS));
    assert_eq!(
        view.toolbar.refresh.aria_label.as_deref(),
        Some(s::REFRESH_ISSUES)
    );
    assert!(state.toolbar_controls().contains(&ToolbarControl::Filters));
    let sections = &view.toolbar.filter_sections;
    assert_eq!(sections[0].0, s::STATE);
    assert_eq!(
        sections[0].1,
        vec![
            (s::OPEN.into(), true),
            (s::CLOSED.into(), false),
            (s::ALL.into(), false)
        ]
    );
    assert_eq!(sections[1].0, s::INVOLVEMENT);
    assert_eq!(
        sections[1].1,
        vec![
            (s::EVERYONE.into(), true),
            (s::OPENED_BY_ME.into(), false),
            (s::MENTIONING_ME.into(), false)
        ]
    );
    assert_eq!(
        view.toolbar.project_choices,
        vec![("Demo Project".into(), true)]
    );
    assert!(
        view.toolbar
            .label_choices
            .iter()
            .any(|(name, checked, _)| name == "bug" && *checked)
    );
    assert!(!view.toolbar.people_choices.is_empty());
    let mut two_hosts = state.clone();
    two_hosts.data_mut().unwrap().trackers.push(TrackerSummary {
        tracker: "linear".into(),
        provider_name: "Linear".into(),
        host: "linear.example.test".into(),
        configured: true,
        detail: None,
        project_count: 2,
    });
    let view_two = super::view(&two_hosts, &Theme::dark(), 600.0, 0);
    let (_, options, chosen) = view_two.toolbar.tracker.as_ref().unwrap();
    assert_eq!(chosen, "");
    assert_eq!(options[0].label, s::ALL);
    assert!(
        options
            .iter()
            .any(|o| o.value == "linear.example.test" && o.label == "Linear (linear.example.test)")
    );
    assert!(
        two_hosts
            .toolbar_controls()
            .contains(&ToolbarControl::Tracker)
    );
    let mut everything = state.clone();
    everything.search.kinds_all = true;
    let ev = super::view(&everything, &Theme::dark(), 600.0, 0);
    assert_eq!(ev.toolbar.breadcrumb, s::ALL_WORK_BREADCRUMB);
    assert_eq!(ev.toolbar.search.placeholder, s::SEARCH_ALL_WORK);
    assert_eq!(
        ev.toolbar.refresh.aria_label.as_deref(),
        Some(s::REFRESH_ALL_WORK)
    );
    let mut selected = state.clone();
    selected.selected_key = Some(issue_entry_key(&open_entry()));
    let sv = super::view(&selected, &Theme::dark(), 600.0, 0);
    assert!(sv.select_issue_hint.is_none());
    assert_eq!(
        sv.start_thread.unwrap().aria_label.as_deref(),
        Some(s::START_THREAD)
    );
    let unselected = super::view(&state, &Theme::dark(), 600.0, 0);
    assert_eq!(unselected.select_issue_hint, Some(s::SELECT_ISSUE_FIRST));
    assert!(unselected.start_thread.is_none());
}

#[test]
fn filters_mutations_and_preferences_share_one_boundary() {
    struct Recorder {
        calls: RefCell<Vec<String>>,
    }
    impl IssueListMutations for Recorder {
        fn reload(&mut self, request: ReloadRequest) {
            self.calls
                .borrow_mut()
                .push(format!("reload:{}", request.targets.len()));
        }
        fn load_more(&mut self, environment_id: &str, host: &str) {
            self.calls
                .borrow_mut()
                .push(format!("more:{environment_id}:{host}"));
        }
        fn retry_next_page(&mut self) {
            self.calls.borrow_mut().push("retry-next".into());
        }
        fn load_filter_candidates(&mut self, scopes: &[CandidateScope]) {
            self.calls
                .borrow_mut()
                .push(format!("candidates:{}", scopes.len()));
        }
        fn refresh(&mut self, all_work: bool) {
            self.calls.borrow_mut().push(format!("refresh:{all_work}"));
        }
        fn select_issue(&mut self, key: &str) {
            self.calls.borrow_mut().push(format!("select:{key}"));
        }
        fn start_thread(&mut self, entry_key: &str) {
            self.calls.borrow_mut().push(format!("thread:{entry_key}"));
        }
        fn save_preferences(&mut self, search: &Search) {
            self.calls.borrow_mut().push(format!(
                "prefs:{}:{}:{}",
                search.status.value(),
                search.who.value(),
                search.labels.len()
            ));
        }
    }
    let mut state = ready();
    let mut recorder = Recorder {
        calls: RefCell::new(Vec::new()),
    };
    apply_filter_change(
        &mut state,
        FilterChange::State(IssueListState::Closed),
        &mut recorder,
    );
    assert_eq!(state.search.status, IssueListState::Closed);
    assert_eq!(
        state.data().unwrap().entries.len(),
        2,
        "filtering happens client-side; state stays loaded"
    );
    apply_filter_change(
        &mut state,
        FilterChange::Who(Involvement::Assigned),
        &mut recorder,
    );
    apply_filter_change(
        &mut state,
        FilterChange::Assignee(Some("demo-viewer".into())),
        &mut recorder,
    );
    assert_eq!(state.search.who, Involvement::Assigned);
    apply_filter_change(&mut state, FilterChange::Assignee(None), &mut recorder);
    assert_eq!(
        state.search.who,
        Involvement::All,
        "clearing the person also leaves assigned-to-me"
    );
    apply_filter_change(
        &mut state,
        FilterChange::ToggleLabel("bug".into()),
        &mut recorder,
    );
    apply_filter_change(
        &mut state,
        FilterChange::ToggleLabel("bug".into()),
        &mut recorder,
    );
    assert!(state.search.labels.is_empty());
    apply_filter_change(
        &mut state,
        FilterChange::ToggleHiddenProject("env-demo".into(), "project-demo".into()),
        &mut recorder,
    );
    assert_eq!(state.search.hide_projects.len(), 1);
    apply_filter_change(&mut state, FilterChange::ShowAllProjects, &mut recorder);
    assert!(state.search.hide_projects.is_empty());
    apply_filter_change(&mut state, FilterChange::Sort(Sort::Created), &mut recorder);
    assert_eq!(state.search.order, Some(Sort::Created));
    apply_filter_change(&mut state, FilterChange::Sort(Sort::Updated), &mut recorder);
    assert_eq!(state.search.order, None);
    apply_filter_change(
        &mut state,
        FilterChange::Host(Some("github.example.test".into())),
        &mut recorder,
    );
    apply_filter_change(
        &mut state,
        FilterChange::Query(Some(" bug ".into())),
        &mut recorder,
    );
    assert_eq!(state.search.q.as_deref(), Some("bug"));
    apply_filter_change(&mut state, FilterChange::ClearFilters, &mut recorder);
    assert_eq!(state.search.status, IssueListState::Open);
    assert_eq!(state.search.q, None);
    assert_eq!(state.search.host, None);
    assert!(dispatch(&state, Mutation::Refresh, &mut recorder));
    assert!(dispatch(
        &state,
        Mutation::LoadMore {
            environment_id: "env-demo".into(),
            host: "github.example.test".into()
        },
        &mut recorder
    ));
    assert!(dispatch(&state, Mutation::Retry, &mut recorder));
    assert!(dispatch(&state, Mutation::RetryNextPage, &mut recorder));
    assert!(dispatch(
        &state,
        Mutation::LoadFilterCandidates {
            scopes: candidate_scopes(&state)
        },
        &mut recorder
    ));
    assert_eq!(candidate_scopes(&state), state.candidate_scopes);
    assert!(dispatch(&state, Mutation::RefreshAll, &mut recorder));
    assert!(dispatch(
        &state,
        Mutation::SelectIssue { key: "k".into() },
        &mut recorder
    ));
    assert!(dispatch(
        &state,
        Mutation::StartThread {
            entry_key: "k".into()
        },
        &mut recorder
    ));
    let calls = recorder.calls.borrow();
    assert_eq!(calls[0], "prefs:closed:all:0");
    assert!(calls.contains(&"refresh:false".to_owned()));
    assert!(calls.contains(&"reload:1".to_owned()));
    assert!(calls.contains(&"more:env-demo:github.example.test".to_owned()));
    assert!(calls.contains(&"retry-next".to_owned()));
    assert!(calls.contains(&"candidates:1".to_owned()));
    assert!(calls.contains(&"refresh:true".to_owned()));
    assert!(calls.contains(&"select:k".to_owned()));
    assert!(calls.contains(&"thread:k".to_owned()));
    let mut denied = ready();
    denied.connection = Connection::Denied;
    let before = calls.len();
    drop(calls);
    assert!(!dispatch(&denied, Mutation::Refresh, &mut recorder));
    assert!(!dispatch(
        &denied,
        Mutation::StartThread {
            entry_key: "k".into()
        },
        &mut recorder
    ));
    assert_eq!(
        recorder.calls.borrow().len(),
        before,
        "denied writes never reach the server"
    );
    let request = reload_request(&state);
    assert_eq!(request.targets.len(), 1);
    assert_eq!(request.targets[0].environment_id, "env-demo");
    assert_eq!(request.search.status, IssueListState::Open);
}

#[test]
fn keyboard_alone_focuses_rows_selects_and_starts_a_thread() {
    struct Recorder {
        calls: RefCell<Vec<String>>,
    }
    impl IssueListMutations for Recorder {
        fn reload(&mut self, _: ReloadRequest) {}
        fn load_more(&mut self, _: &str, _: &str) {}
        fn retry_next_page(&mut self) {}
        fn load_filter_candidates(&mut self, _: &[CandidateScope]) {}
        fn refresh(&mut self, _: bool) {
            self.calls.borrow_mut().push("refresh".into());
        }
        fn select_issue(&mut self, key: &str) {
            self.calls.borrow_mut().push(format!("select:{key}"));
        }
        fn start_thread(&mut self, entry_key: &str) {
            self.calls.borrow_mut().push(format!("thread:{entry_key}"));
        }
        fn save_preferences(&mut self, _: &Search) {}
    }
    let mut state = ready();
    state.search.status = IssueListState::All;
    let mut recorder = Recorder {
        calls: RefCell::new(Vec::new()),
    };
    assert_eq!(handle_key(&state, "ArrowDown"), Some(Intent::FocusRow(1)));
    assert_eq!(handle_key(&state, "ArrowUp"), Some(Intent::FocusRow(0)));
    assert_eq!(handle_key(&state, "Tab"), Some(Intent::FocusControl(1)));
    assert_eq!(
        handle_key(&state, "Shift+Tab"),
        Some(Intent::FocusControl(0))
    );
    assert_eq!(handle_key(&state, "f"), Some(Intent::OpenFilters));
    assert_eq!(handle_key(&state, "Enter"), Some(Intent::SelectRow(0)));
    assert_eq!(handle_key(&state, "t"), Some(Intent::StartThread(0)));
    assert_eq!(handle_key(&state, "r"), Some(Intent::Refresh));
    assert_eq!(handle_key(&state, "Escape"), Some(Intent::Back));
    let row = focused_row_entry(&state).unwrap();
    assert_eq!(row.key, "12");
    assert_eq!(
        activate_intent(&mut state, Intent::SelectRow(1), &mut recorder),
        Some(Mutation::SelectIssue {
            key: issue_entry_key(&closed_entry())
        })
    );
    let selected_key = issue_entry_key(&closed_entry());
    assert_eq!(state.selected_key.as_deref(), Some(selected_key.as_str()));
    assert!(activate_intent(&mut state, Intent::StartThread(0), &mut recorder).is_some());
    assert!(activate_intent(&mut state, Intent::Refresh, &mut recorder).is_some());
    assert_eq!(
        *recorder.calls.borrow(),
        vec![
            "select:project-demo\u{0}github.example.test\u{0}demo/repo\u{0}9",
            "thread:project-demo\u{0}github.example.test\u{0}demo/repo\u{0}12",
            "refresh"
        ]
    );
    assert_eq!(control_index(&state, ToolbarControl::Filters), 3);
    state.filter_menu_open = false;
    let _ = activate_intent(&mut state, Intent::OpenFilters, &mut recorder);
    assert!(state.filter_menu_open);
    let _ = activate_intent(&mut state, Intent::CloseFilters, &mut recorder);
    assert!(!state.filter_menu_open);
    let empty = ScreenState::loading();
    assert_eq!(handle_key(&empty, "Enter"), None);
    assert_eq!(handle_key(&empty, "t"), None);
}

#[test]
fn long_lists_draw_only_the_visible_window_and_stay_pure() {
    let mut state = ready();
    let mut data = recorded_data();
    data.entries = (0..200)
        .map(|i| {
            let mut entry = open_entry();
            entry.key = format!("issue-{i}");
            entry.display_key = format!("#{i}");
            entry.title = format!("Issue {i}");
            entry.updated_at = format!("2026-12-{:02}T10:00:00Z", 28 - (i % 28));
            entry
        })
        .collect();
    state.load = LoadState::Ready(data);
    assert_eq!(build_items(&state).len(), 201);
    let view = super::view(&state, &Theme::dark(), 100.0, 0);
    assert_eq!(view.total_items, 201);
    assert!(
        view.items.len() <= 3,
        "header plus only visible rows, got {}",
        view.items.len()
    );
    let scrolled = super::view(&state, &Theme::dark(), 100.0, 150);
    assert_eq!(scrolled.items[0].index, 150);
    assert!(
        scrolled
            .items
            .iter()
            .any(|item| matches!(&item.item, ListItem::Row(_)))
    );
    assert_eq!(ui::visible_range(0, 0, 600.0, 56.0), 0..0);
    assert_eq!(
        super::view(&state, &Theme::dark(), 600.0, 0),
        super::view(&state, &Theme::dark(), 600.0, 0),
        "no timer-driven repaint"
    );
    let layout = super::view(&state, &Theme::dark(), 900.0, 0).layout;
    assert_eq!(layout.width, 900.0);
    assert_eq!(layout.content_width, 900.0);
    assert!(!layout.compact);
    assert!(ui::layout_at(840.0, 56.0).compact);
    let light_rows: Vec<RowModel> = super::view(&state, &Theme::light(), 900.0, 0)
        .items
        .into_iter()
        .filter_map(|item| {
            if let ListItem::Row(row) = item.item {
                Some(row)
            } else {
                None
            }
        })
        .collect();
    let dark_rows: Vec<RowModel> = super::view(&state, &Theme::dark(), 900.0, 0)
        .items
        .into_iter()
        .filter_map(|item| {
            if let ListItem::Row(row) = item.item {
                Some(row)
            } else {
                None
            }
        })
        .collect();
    assert_eq!(light_rows, dark_rows);
    assert_eq!(
        super::view(&state, &Theme::dark(), 0.0, 0).items.len(),
        201,
        "zero-height means everything for screenshots"
    );
}
