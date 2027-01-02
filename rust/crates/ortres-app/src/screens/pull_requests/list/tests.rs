use std::pin::Pin;
use std::sync::Mutex;

use core::prelude::v1::test;
use ortres_client::connection::{ConnectionStatus, RpcError, RpcStream};

use super::*;
use crate::data::{Data, EnvironmentTransport, LOCAL_ENVIRONMENT};
use crate::shell::route::Route;

type Reply<T> = Pin<Box<dyn Future<Output = Result<T, RpcError>> + Send>>;

struct Recorded {
    calls: Mutex<Vec<(String, Value)>>,
    refuse: bool,
}

impl EnvironmentTransport for Recorded {
    fn status(&self) -> ConnectionStatus {
        ConnectionStatus::Connected
    }
    fn server_config(&self) -> Option<Arc<Value>> {
        None
    }
    fn call(&self, method: String, payload: Value) -> Reply<Value> {
        let mut answer = match method.as_str() {
            LIST => recorded_fixture(),
            STATS => json!({ "stats": [{
                "projectId": "project-garden",
                "repository": "example/garden",
                "number": 112,
                "additions": 20,
                "deletions": 1,
            }] }),
            _ => json!({}),
        };
        if payload.get("cursors").is_some() {
            answer["entries"] = json!([answer["entries"][0], {
                "host": "github.com",
                "projectId": "project-garden",
                "repository": "example/garden",
                "number": 90,
                "title": "Plant the hedge",
                "url": "https://github.com/example/garden/pull/90",
                "state": "open",
            }]);
            answer["truncated"] = json!(false);
            answer["nextCursors"] = json!({});
        }
        self.calls.lock().unwrap().push((method, payload));
        let refuse = self.refuse;
        Box::pin(async move {
            if refuse {
                Err(RpcError::Fail(json!({ "message": "The host is away" })))
            } else {
                Ok(answer)
            }
        })
    }
    fn subscribe(&self, _: String, _: Value) -> Reply<RpcStream> {
        Box::pin(async { Err(RpcError::Disconnected) })
    }
}

fn answer() -> Answer {
    serde_json::from_value(recorded_fixture()).unwrap()
}

fn numbers(entries: &[Entry]) -> Vec<u64> {
    entries.iter().map(|it| it.number).collect()
}

fn open(
    cx: &mut TestAppContext,
    refuse: bool,
) -> (
    tokio::runtime::Runtime,
    Arc<Recorded>,
    WindowHandle<PullRequestList>,
) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let server = Arc::new(Recorded {
        calls: Mutex::new(Vec::new()),
        refuse,
    });
    let data = Data::new(runtime.handle(), || {});
    data.add_transport(LOCAL_ENVIRONMENT, server.clone(), None);
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
        cx.set_global(Live::with_data(Arc::new(data)));
    });
    let window = cx.add_window(|window, cx| {
        PullRequestList::live(Theme::light(), Search::default(), window, cx)
    });
    cx.run_until_parked();
    (runtime, server, window)
}

fn lists(server: &Recorded) -> Vec<Value> {
    let calls = server.calls.lock().unwrap();
    calls
        .iter()
        .filter(|(method, _)| method == LIST)
        .map(|(_, payload)| payload.clone())
        .collect()
}

#[gpui_kit::test]
fn reads_the_list_its_partitions_and_the_missing_counts(cx: &mut TestAppContext) {
    let (_runtime, server, window) = open(cx, false);
    let asked: Vec<_> = lists(&server)
        .iter()
        .map(|payload| payload["involvement"].clone())
        .collect();
    assert_eq!(asked, ["all", "authored", "reviewing"]);
    window
        .update(cx, |screen, _, _| {
            let held = &screen.list.value.as_ref().unwrap().entries;
            let counted = held.iter().find(|it| it.number == 112).unwrap();
            assert_eq!((counted.additions, counted.deletions), (20, 1));
        })
        .unwrap();
}

#[gpui_kit::test]
fn the_next_page_follows_the_rows_already_held(cx: &mut TestAppContext) {
    let (_runtime, server, window) = open(cx, false);
    window
        .update(cx, |screen, _, cx| screen.load_more(cx))
        .unwrap();
    cx.run_until_parked();
    let next = lists(&server)
        .into_iter()
        .find(|payload| payload.get("cursors").is_some())
        .unwrap();
    assert_eq!(next["cursors"], json!({ "github.com": "page-2" }));
    window
        .update(cx, |screen, _, _| {
            let held = &screen.list.value.as_ref().unwrap().entries;
            assert_eq!(held.len(), 7);
            assert_eq!(held.last().unwrap().number, 90);
        })
        .unwrap();
}

#[test]
fn the_numbers_of_the_tabs_are_exact_or_left_out() {
    let mut answer = answer();
    answer.truncated = true;
    let counts = model::tab_counts(&Search::default(), &answer);
    assert_eq!(counts.len(), 1);
    assert_eq!(counts[&Tab::Open], (answer.entries.len(), true));

    answer.truncated = false;
    answer.next_cursors.clear();
    let counts = model::tab_counts(&Search::default(), &answer);
    assert_eq!(counts[&Tab::Mine], (2, false));
}

#[gpui_kit::test]
fn a_tab_is_no_filter_and_every_filter_has_a_chip(cx: &mut TestAppContext) {
    let (_runtime, server, window) = open(cx, false);
    for (name, tab) in Tab::ALL {
        assert_eq!(Tab::parse(name), Some(tab));
        window
            .update(cx, |screen, _, cx| {
                screen.change(cx, |search| tab.apply(search));
                assert_eq!(Tab::of(&screen.search), Some(tab));
                assert!(screen.chips(cx).is_empty());
            })
            .unwrap();
        cx.run_until_parked();
    }
    // Finished ones are read in two halves.
    let states: Vec<_> = lists(&server)
        .iter()
        .map(|it| it["state"].clone())
        .collect();
    assert!(states.contains(&json!("merged")) && states.contains(&json!("closed")));
    window
        .update(cx, |screen, _, cx| {
            screen.change(cx, |search| {
                search.labels = vec!["bug".to_owned(), "pump".to_owned()];
                search.review = Some("approved".to_owned());
                search.conflicts = true;
            });
            let chips = screen.chips(cx);
            let labels: Vec<_> = chips.iter().map(|chip| chip.label.as_str()).collect();
            assert_eq!(
                labels,
                [
                    "Labels: bug",
                    "Labels: pump",
                    "Review: Approved",
                    "Merge conflicts: With merge conflicts"
                ]
            );
            assert_eq!(screen.search.cleared().state, model::FINISHED);
        })
        .unwrap();
}

#[test]
fn unmerged_ones_wait_for_the_page_of_their_time() {
    let mut merged = answer();
    merged.entries.truncate(2);
    merged.truncated = false;
    merged.next_cursors.clear();
    let mut old = merged.entries[0].clone();
    old.number = 7;
    old.updated_at = "2020-01-01T00:00:00Z".to_owned();
    let unmerged = [old];
    assert_eq!(model::finished(&merged, &unmerged).len(), 3);
    merged.truncated = true;
    assert_eq!(model::finished(&merged, &unmerged).len(), 2);
}

#[gpui_kit::test]
fn a_filter_asks_again_and_an_order_does_not(cx: &mut TestAppContext) {
    let (_runtime, server, window) = open(cx, false);
    let before = lists(&server).len();
    window
        .update(cx, |screen, _, cx| {
            screen.change(cx, |search| search.sort = Sort::Newest);
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(lists(&server).len(), before);
    window
        .update(cx, |screen, _, cx| {
            screen.change(cx, |search| search.draft = Some("only".to_owned()));
        })
        .unwrap();
    cx.run_until_parked();
    let asked = lists(&server)[before].clone();
    assert_eq!(asked["filters"], json!({ "draft": "only" }));
}

#[gpui_kit::test]
fn a_failed_read_keeps_no_rows_and_can_be_tried_again(cx: &mut TestAppContext) {
    let (_runtime, _, window) = open(cx, true);
    window
        .update(cx, |screen, _, _| {
            assert!(screen.list.error.is_some());
            assert!(!screen.list.pending);
            assert!(screen.rows.rows.is_empty());
        })
        .unwrap();
}

#[test]
fn the_viewers_own_lead_then_what_waits_for_them() {
    let groups = model::group(&answer(), &[], &[]);
    let shown: Vec<_> = groups
        .iter()
        .map(|it| (it.role, numbers(&it.entries)))
        .collect();
    assert_eq!(
        shown,
        [
            (GroupRole::Authored, vec![128, 131]),
            (GroupRole::ReviewRequested, vec![126]),
            (GroupRole::Others, vec![119, 117, 112]),
        ]
    );
}

#[test]
fn own_pull_requests_outside_the_first_page_are_shown_once() {
    let mut held = answer();
    let mine = held.entries.remove(0);
    let groups = model::group(&held, &[mine], &[]);
    assert_eq!(numbers(&groups[0].entries), [128, 131]);
}

#[test]
fn what_can_merge_comes_first_and_conflicts_last() {
    let mut groups = vec![model::Group {
        role: GroupRole::Others,
        entries: answer().entries,
    }];
    model::sort_groups(&mut groups, &Search::default());
    assert_eq!(numbers(&groups[0].entries), [128, 117, 131, 126, 112, 119]);
}

#[test]
fn unmeasured_rows_come_last_in_both_orders_of_size() {
    for sort in [Sort::Largest, Sort::Smallest] {
        let mut groups = vec![model::Group {
            role: GroupRole::Others,
            entries: answer().entries,
        }];
        let search = Search {
            sort,
            ..Search::default()
        };
        model::sort_groups(&mut groups, &search);
        assert_eq!(numbers(&groups[0].entries).last(), Some(&112));
    }
}

#[test]
fn typed_qualifiers_become_filters_and_win_over_the_menu() {
    let search = Search {
        query: "label:sensors draft:false pump".to_owned(),
        labels: vec!["feature".to_owned()],
        ..Search::default()
    };
    let payload = search.payload("all", PAGE, None);
    assert_eq!(payload["query"], "pump");
    assert_eq!(payload["filters"]["labels"], json!([["sensors"]]));
    assert_eq!(payload["filters"]["draft"], "hide");
}

#[test]
fn the_address_names_the_filters_and_drops_what_it_does_not_know() {
    let route = Route::parse("/pull-requests?state=merged&sort=newest&projectId=p1&review=maybe");
    let search = Search::from_route(&route);
    assert_eq!(search.state, "merged");
    assert_eq!(search.sort, Sort::Newest);
    assert_eq!(search.project.as_deref(), Some("p1"));
    assert_eq!(search.review, None);
    let cleared = search.cleared();
    assert_eq!(cleared.review, None);
    assert_eq!(cleared.project.as_deref(), Some("p1"));
}

#[test]
fn a_number_outranks_a_title_and_a_hidden_match_says_so() {
    let entries = answer().entries;
    assert_eq!(model::match_score(&entries[0], "#128"), 100);
    assert_eq!(model::match_score(&entries[0], "rain barrel"), 80);
    assert!(model::matched_elsewhere(&entries[0], "tomatoes"));
}

#[test]
fn a_saved_view_keeps_the_search_and_its_name_is_single() {
    let search = Search {
        involvement: "reviewing".to_owned(),
        labels: vec!["b".to_owned(), "a".to_owned()],
        query: "fix".to_owned(),
        ..Search::default()
    };
    let kept = Search::from_preferences(&search.preferences());
    assert_eq!(kept.preferences(), search.preferences());
    assert_eq!(kept.labels, ["a", "b"]);
    let views = [super::views::SavedView {
        id: "one".to_owned(),
        name: "Mine".to_owned(),
        preferences: search.preferences(),
    }];
    assert!(super::views::name_error(" mine ", &views, None).is_some());
    assert_eq!(super::views::name_error("mine", &views, Some("one")), None);
    assert!(super::views::name_error("  ", &views, None).is_some());
}

#[gpui_kit::test]
fn the_project_and_the_order_come_back_on_the_next_visit(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
        cx.set_global(Live::offline());
    });
    let (list, cx) = cx.add_window_view(|window, cx| {
        PullRequestList::live(Theme::light(), Search::default(), window, cx)
    });
    list.update(cx, |list, cx| {
        list.change(cx, |search| {
            search.project = Some("p1".to_owned());
            search.sort = Sort::parse("newest");
            search.author = Some("fern".to_owned());
        });
    });
    let opened = |path: &str, cx: &mut VisualTestContext| {
        cx.update(|_, cx| Search::opening(&Route::parse(path), cx))
    };
    let next = opened("/pull-requests", cx);
    assert_eq!(next.project.as_deref(), Some("p1"));
    assert_eq!(next.sort, Sort::parse("newest"));
    // A filter is not remembered, and an address that says what to show wins.
    assert_eq!(next.author, None);
    assert_eq!(opened("/pull-requests?state=closed", cx).project, None);
}

#[gpui_kit::test]
fn a_filter_picked_before_the_first_answer_is_remembered(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
        cx.set_global(Live::offline());
    });
    let mut remembered = Search::default();
    Tab::Mine.apply(&mut remembered);
    let (list, cx) = cx.add_window_view(|window, cx| {
        let mut list = PullRequestList::live(Theme::light(), remembered, window, cx);
        list.remembered = true;
        list
    });
    list.update(cx, |list, cx| {
        list.change(cx, |search| Tab::NeedsMyReview.apply(search));
    });
    let next = cx.update(|_, cx| Search::opening(&Route::parse("/pull-requests"), cx));
    assert_eq!(Tab::of(&next), Some(Tab::NeedsMyReview));
}
