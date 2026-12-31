use std::pin::Pin;
use std::sync::Mutex;

use core::prelude::v1::test;
use ortres_client::connection::{RpcError, RpcStream};

use super::*;
use crate::data::{Data, EnvironmentTransport, LOCAL_ENVIRONMENT};

type Reply<T> = Pin<Box<dyn Future<Output = Result<T, RpcError>> + Send>>;

fn recorded() -> Value {
    serde_json::from_str(include_str!("fixture.json")).unwrap()
}

fn listed(recorded: &Value, count: usize, hidden: Option<&str>) -> Vec<Group> {
    let environments = recorded["environments"].as_array().unwrap();
    let pages: Vec<Page> = environments[..count]
        .iter()
        .map(|it| Page {
            key: it["key"].as_str().unwrap(),
            label: it["label"].as_str().unwrap(),
            snapshot: Some(&it["snapshot"]),
            hidden_tags: hidden.map(|tag| vec![tag.to_owned()]),
            live: Vec::new(),
        })
        .collect();
    groups(&pages)
}

fn ids(group: &Group) -> Vec<&str> {
    group.threads.iter().map(|it| it.id.as_str()).collect()
}

#[test]
fn projects_list_their_newest_archived_threads_first() {
    let recorded = recorded();
    let groups = listed(&recorded, 1, None);
    let titles: Vec<&str> = groups.iter().map(|it| it.title.as_str()).collect();
    assert_eq!(titles, ["Shop", "Docs"]);
    assert_eq!(ids(&groups[0]), ["thread-4", "thread-1", "thread-5"]);
    assert_eq!(groups[0].threads[0].environment, None);
}

#[test]
fn environments_are_named_only_when_there_are_several() {
    let recorded = recorded();
    let groups = listed(&recorded, 2, None);
    assert_eq!(groups.len(), 3);
    let named = |at: usize| groups[at].threads[0].environment.as_deref();
    assert_eq!(
        (named(0), named(2)),
        (Some("Workstation"), Some("Build server"))
    );
}

#[test]
fn a_hidden_tag_hides_the_thread_and_its_subagents() {
    let recorded = recorded();
    let groups = listed(&recorded, 1, Some("private"));
    assert_eq!(ids(&groups[0]), ["thread-1"]);
    let settings = json!({ "hideTaggedThreads": true, "hiddenThreadTags": [" private ", ""] });
    assert_eq!(hidden_tags(&settings), Some(vec!["private".to_owned()]));
    assert_eq!(
        hidden_tags(&json!({ "hiddenThreadTags": ["private"] })),
        None
    );
}

#[test]
fn only_rows_near_the_visible_part_are_drawn() {
    assert_eq!(near(3, 70., &(-600.0..1400.0)), 0..3);
    assert_eq!(near(1000, 0., &(6700.0..8040.0)), 100..120);
    assert_eq!(near(10, 0., &(6700.0..8040.0)), 10..10);
}

#[test]
fn times_read_like_the_web_app() {
    let minute = 60_000;
    let labels = [30_000, 5 * minute, 125 * minute, 49 * 60 * minute].map(copy::ago);
    assert_eq!(labels, ["just now", "5m ago", "2h ago", "2d ago"]);
}

struct Recorded {
    calls: Mutex<Vec<(String, Value)>>,
}

impl EnvironmentTransport for Recorded {
    fn status(&self) -> ConnectionStatus {
        ConnectionStatus::Connected
    }
    fn server_config(&self) -> Option<Arc<Value>> {
        Some(Arc::new(json!({ "settings": {} })))
    }
    fn call(&self, method: String, payload: Value) -> Reply<Value> {
        let answer = if method == "orchestration.getArchivedShellSnapshot" {
            recorded()["environments"][0]["snapshot"].clone()
        } else {
            json!({ "sequence": 43 })
        };
        self.calls.lock().unwrap().push((method, payload));
        Box::pin(async move { Ok(answer) })
    }
    fn subscribe(&self, _: String, _: Value) -> Reply<RpcStream> {
        Box::pin(async { Err(RpcError::Disconnected) })
    }
}

#[gpui_kit::test]
fn a_thread_is_deleted_only_after_a_yes(cx: &mut TestAppContext) {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let server = Arc::new(Recorded {
        calls: Mutex::new(Vec::new()),
    });
    let data = Data::new(runtime.handle(), || {});
    data.add_transport(LOCAL_ENVIRONMENT, server.clone(), None);
    cx.update(|cx| {
        cx.set_global(Live::with_data(Arc::new(data)));
        gpui_kit::init(cx);
        crate::theme::apply_to_gpui_kit(&Theme::light(), cx);
    });
    let (screen, window) = cx.add_window_view(|_, cx| ArchivedScreen::new(cx));
    window.run_until_parked();
    screen.update(window, |screen, cx| {
        let thread = screen.groups[0].threads[0].clone();
        screen.ask(Action::Delete, &thread, cx);
        assert_eq!(screen.asked, Some(thread));
    });
    window.run_until_parked();
    assert_eq!(server.calls.lock().unwrap().len(), 1);
    screen.update(window, |screen, cx| {
        let thread = screen.asked.take().unwrap();
        screen.act(Action::Delete, &thread, cx);
    });
    window.run_until_parked();
    let calls = server.calls.lock().unwrap();
    assert_eq!(calls[1].0, "orchestration.dispatchCommand");
    assert_eq!(calls[1].1["type"], "thread.delete");
    assert_eq!(calls[1].1["threadId"], "thread-4");
    assert_eq!(calls[2].0, "orchestration.getArchivedShellSnapshot");
}
