use std::pin::Pin;
use std::sync::Mutex;

use core::prelude::v1::test;
use ortres_client::connection::{ConnectionStatus, RpcError, RpcStream};

use super::*;
use crate::data::{Data, EnvironmentTransport, LOCAL_ENVIRONMENT};

type Reply<T> = Pin<Box<dyn Future<Output = Result<T, RpcError>> + Send>>;

struct Recorded {
    calls: Mutex<Vec<Value>>,
    issues: bool,
}

impl EnvironmentTransport for Recorded {
    fn status(&self) -> ConnectionStatus {
        ConnectionStatus::Connected
    }
    fn server_config(&self) -> Option<Arc<Value>> {
        Some(Arc::new(
            json!({ "environment": { "capabilities": { "issues": self.issues } } }),
        ))
    }
    fn call(&self, _: String, payload: Value) -> Reply<Value> {
        let mut answer = recorded_fixture();
        let next = payload.get("cursors").is_some();
        if next {
            let mut entry = answer["entries"][0].clone();
            entry["key"] = json!("12");
            entry["displayKey"] = json!("#12");
            entry["url"] = json!("https://github.com/example/garden/issues/12");
            entry["updatedAt"] = json!("2026-01-01T00:00:00Z");
            answer["entries"] = json!([entry]);
            answer["nextCursors"] = json!({});
        }
        self.calls.lock().unwrap().push(payload);
        Box::pin(async move { Ok(answer) })
    }
    fn subscribe(&self, _: String, _: Value) -> Reply<RpcStream> {
        Box::pin(async { Err(RpcError::Disconnected) })
    }
}

fn open(
    cx: &mut TestAppContext,
    issues: bool,
) -> (
    tokio::runtime::Runtime,
    Arc<Recorded>,
    WindowHandle<IssueList>,
) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let server = Arc::new(Recorded {
        calls: Mutex::new(Vec::new()),
        issues,
    });
    let data = Data::new(runtime.handle(), || {});
    data.add_transport(LOCAL_ENVIRONMENT, server.clone(), None);
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
        cx.set_global(Live::with_data(Arc::new(data)));
    });
    let window =
        cx.add_window(|window, cx| IssueList::live(Theme::light(), Search::default(), window, cx));
    cx.run_until_parked();
    (runtime, server, window)
}

fn keys(screen: &IssueList) -> Vec<String> {
    screen.issues().map(|it| it.display_key.clone()).collect()
}

#[gpui_kit::test]
fn the_next_page_belongs_to_one_tracker(cx: &mut TestAppContext) {
    let (_runtime, server, window) = open(cx, true);
    window
        .update(cx, |screen, _, cx| {
            assert_eq!(keys(screen), ["#97", "#94", "#88", "#81", "GAR-12"]);
            screen.load_more("github.com", cx);
        })
        .unwrap();
    cx.run_until_parked();
    let asked = server.calls.lock().unwrap().last().unwrap().clone();
    assert_eq!(
        asked["cursors"],
        json!({ "github.com example/garden": "page-2" })
    );
    window
        .update(cx, |screen, _, _| {
            assert_eq!(keys(screen), ["#97", "#94", "#88", "#81", "#12", "GAR-12"]);
            let more = |row: &Row| matches!(row, Row::More { .. });
            assert!(!screen.rows.rows.iter().any(more));
        })
        .unwrap();
}

#[gpui_kit::test]
fn a_chosen_tracker_hides_the_others(cx: &mut TestAppContext) {
    let (_runtime, server, window) = open(cx, true);
    window
        .update(cx, |screen, _, cx| {
            screen.change(cx, |search| search.host = Some("linear.app".to_owned()));
        })
        .unwrap();
    cx.run_until_parked();
    assert_eq!(server.calls.lock().unwrap()[1]["host"], "linear.app");
    window
        .update(cx, |screen, _, _| {
            assert_eq!(keys(screen), ["GAR-12"]);
            assert_eq!(screen.trackers().len(), 2);
        })
        .unwrap();
}

#[gpui_kit::test]
fn a_server_without_issues_is_not_asked(cx: &mut TestAppContext) {
    let (_runtime, server, window) = open(cx, false);
    assert!(server.calls.lock().unwrap().is_empty());
    window
        .update(cx, |screen, _, _| assert_eq!(screen.supported, Some(false)))
        .unwrap();
}

#[test]
fn the_address_names_the_filters_and_the_server_gets_them() {
    let route =
        Route::parse("/issues?who=mentioned&status=closed&order=created&label=%5B%22bug%22%5D");
    let search = Search::from_route(&route);
    let payload = search.payload();
    assert_eq!(payload["state"], "closed");
    assert_eq!(payload["involvement"], "mentioned");
    assert_eq!(payload["labels"], json!(["bug"]));
    assert_eq!(payload["sort"], "created");
    assert_eq!(payload.get("query"), None);
    assert_eq!(search.cleared().payload()["state"], "open");
}

#[test]
fn the_address_of_an_issue_opens_its_page() {
    let issue: Issue = serde_json::from_value(recorded_fixture()["entries"][0].clone()).unwrap();
    let route = Route::parse(&issue.reference().route());
    assert_eq!(route.query_value("key").as_deref(), Some("97"));
    assert_eq!(
        route.query_value("scope").as_deref(),
        Some("example/garden")
    );
    assert_eq!(
        route.query_value("selectedHost").as_deref(),
        Some("github.com")
    );
}

#[gpui_kit::test]
fn hidden_projects_and_the_order_come_back_on_the_next_visit(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
        cx.set_global(Live::offline());
    });
    let (list, cx) = cx.add_window_view(|window, cx| {
        IssueList::live(Theme::light(), Search::default(), window, cx)
    });
    list.update(cx, |list, cx| {
        list.change(cx, |search| {
            search.hidden = vec!["p2".to_owned()];
            search.created_first = true;
            search.status = "closed".to_owned();
        });
    });
    let next = cx.update(|_, cx| Search::opening(&Route::parse("/issues"), cx));
    assert_eq!(next.hidden, ["p2"]);
    assert!(next.created_first);
    assert_eq!(next.status, "open");
}

#[gpui_kit::test]
fn a_filter_picked_before_the_first_answer_is_remembered(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
        cx.set_global(Live::offline());
    });
    let (list, cx) = cx.add_window_view(|window, cx| {
        let mut list = IssueList::live(Theme::light(), Search::default(), window, cx);
        list.remembered = true;
        list
    });
    list.update(cx, |list, cx| {
        list.change(cx, |search| search.set_quick("mentioned"));
    });
    let next = cx.update(|_, cx| Search::opening(&Route::parse("/issues"), cx));
    assert_eq!(next.who, "mentioned");
}
