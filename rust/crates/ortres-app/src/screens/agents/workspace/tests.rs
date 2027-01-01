use std::pin::Pin;
use std::sync::Mutex;

use core::prelude::v1::test;
use ortres_client::connection::{RpcError, RpcStream};

use super::cards::{Stage, board_cards, board_tasks, team_tasks};
use super::document::{Status, deletion_countdown, shown_status, team_status};
use super::*;
use crate::data::{Data, EnvironmentTransport, LOCAL_ENVIRONMENT};

fn doc() -> Value {
    document::parse(
        &super::super::recorded()["workspace"].to_string(),
        "project-app",
    )
    .unwrap()
}

#[test]
fn a_team_shows_its_most_pressing_status() {
    let doc = doc();
    assert_eq!(
        shown_status(&doc, document::agent(&doc, "kim").unwrap()),
        Status::Failed
    );
    assert_eq!(team_status(&doc, "nobody"), Status::Idle);
}

#[test]
fn a_document_that_cannot_be_read_is_never_taken_for_an_empty_one() {
    assert!(document::parse("not json", "p").is_none());
    assert!(document::parse("{}", "p").is_none());
    assert!(document::parse(&document::empty("p").to_string(), "p").is_some());
}

#[test]
fn cards_stand_in_the_column_of_their_work() {
    let doc = doc();
    let tasks = team_tasks(&doc, "team-shop");
    assert_eq!(board_tasks(&tasks).len(), 8);
    let cards = board_cards(&doc, "team-shop");
    assert_eq!(cards[&1].stage, Stage::Working);
    assert_eq!(cards[&2].stage, Stage::Todo);
    assert_eq!(cards[&4].stage, Stage::NeedsYou);
}

/// Leo's first run failed and Mia took it over; the run she handed on was taken back to To do,
/// whose card stands first in the list.
#[test]
fn a_card_taken_back_to_to_do_hides_its_older_runs() {
    let mut doc = doc();
    let run = |id: &str, at: u32, more: Value| {
        let mut task = json!({
            "id": id, "agentId": "leo", "title": "card #90: Fix the login", "status": "stopped",
            "progress": 0, "startedAt": format!("2026-12-31T10:{at:02}:00.000Z"),
            "finishedAt": null, "result": "", "assignedBy": "mia", "card": 90,
        });
        for (key, value) in more.as_object().unwrap() {
            task[key] = value.clone();
        }
        task
    };
    let waiting = json!({
        "agentId": "mia", "status": "queued", "supersedes": "second",
        "queue": { "groupId": "team-shop", "key": "card-90", "manual": true },
    });
    let takeover = json!({
        "agentId": "mia", "status": "completed", "assignedBy": null,
        "supersedes": "first", "takeover": true,
    });
    let second = json!({ "supersedes": "takeover", "returned": true });
    let mut takeover = run("takeover", 2, takeover);
    takeover.as_object_mut().unwrap().remove("assignedBy");
    let tasks = doc["tasks"].as_array_mut().unwrap();
    tasks.insert(0, run("second:todo", 4, waiting));
    tasks.extend([
        run("first", 1, json!({})),
        takeover,
        run("second", 3, second),
    ]);

    let tasks = team_tasks(&doc, "team-shop");
    let shown: Vec<&str> = board_tasks(&tasks)
        .into_iter()
        .filter(|task| task["card"] == 90)
        .map(|task| text(task, "id"))
        .collect();
    assert_eq!(shown, ["second:todo"]);
    assert_eq!(board_cards(&doc, "team-shop")[&90].stage, Stage::Todo);
}

#[test]
fn deleting_a_team_can_be_undone() {
    let mut doc = doc();
    edits::delete_group(&mut doc, "team-shop", false);
    let group = document::group(&doc, "team-shop").unwrap();
    assert!(document::is_deleted(group));
    assert!(!document::is_visible_agent(
        &doc,
        document::agent(&doc, "leo").unwrap()
    ));
    edits::restore_group(&mut doc, "team-shop");
    assert!(!document::is_deleted(
        document::group(&doc, "team-shop").unwrap()
    ));
    assert_eq!(deletion_countdown(61_000), "1:01");
}

#[test]
fn a_team_whose_name_was_taken_comes_back_under_another() {
    let mut doc = doc();
    edits::delete_group(&mut doc, "team-shop", false);
    assert_eq!(edits::restored_name(&doc, "team-shop"), None);
    let mut other = document::group(&doc, "team-shop").unwrap().clone();
    other["id"] = json!("team-new");
    other.as_object_mut().unwrap().remove("deletedAt");
    let name = text(&other, "name").to_owned();
    doc["groups"].as_array_mut().unwrap().push(other);
    edits::restore_group(&mut doc, "team-shop");
    let back = document::group(&doc, "team-shop").unwrap();
    assert_eq!(text(back, "name"), format!("{name} (restored)"));
}

#[test]
fn a_manager_stays_in_its_team_and_others_can_leave() {
    let mut doc = doc();
    // Members stay while the team works.
    assert!(!edits::can_leave_team(&doc, "ada"));
    for agent in doc["agents"].as_array_mut().unwrap() {
        agent["status"] = json!("idle");
    }
    for task in doc["tasks"].as_array_mut().unwrap() {
        task["status"] = json!("completed");
    }
    assert!(!edits::can_leave_team(&doc, "mia"));
    assert!(edits::can_leave_team(&doc, "ada"));
    let links = list(&doc, "edges").len();
    edits::delete_agent(&mut doc, "ada", &["t1".into()], &[]);
    assert!(document::agent(&doc, "ada").is_none());
    let at_ada = |edge: &&Value| text(edge, "source") == "ada" || text(edge, "target") == "ada";
    assert!(!list(&doc, "edges").iter().any(|edge| at_ada(&edge)));
    assert_eq!(list(&doc, "deletedAgents").len(), 1);

    assert_eq!(edits::restore_agent(&mut doc, "ada"), None);
    assert!(list(&doc, "deletedAgents").is_empty());
    let back = list(&doc, "agents").last().unwrap();
    assert_eq!(text(back, "name"), "Ada");
    assert!(some_text(back, "groupId").is_some() && text(back, "id") != "ada");
    assert_eq!(list(&doc, "edges").len(), links);
}

#[test]
fn a_deleted_agent_comes_back_with_its_chat_and_under_a_free_name() {
    let mut doc = json!({
        "agents": [{ "id": "a", "name": "Leo", "groupId": null, "parentId": null }],
        "groups": [], "edges": [], "messages": { "a": [{ "id": "m", "text": "Hi" }] },
        "tasks": [{ "id": "t", "agentId": "a", "status": "completed" }],
        "groupRequests": [{ "id": "r", "agentId": "a", "status": "running" }],
    });
    edits::delete_agent(&mut doc, "a", &[], &[]);
    assert!(list(&doc, "agents").is_empty() && list(&doc, "groupRequests").is_empty());
    assert!(document::messages(&doc, "a").is_empty());
    assert!(team_form::is_name_deleted(&doc, None, "leo"));
    let other = json!({ "id": "b", "name": "Leo", "groupId": null });
    list_mut_agents(&mut doc).push(other);
    let name = edits::restore_agent(&mut doc, "a");
    assert_eq!(name.as_deref(), Some("Leo (restored)"));
    let id = text(list(&doc, "agents").last().unwrap(), "id").to_owned();
    assert_eq!(document::messages(&doc, &id).len(), 1);
    assert_eq!(text(&list(&doc, "tasks")[0], "agentId"), id);
}

#[test]
fn a_restored_member_keeps_what_it_said_in_the_team_chat() {
    let mut doc = json!({
        "agents": [{ "id": "a", "name": "Leo", "groupId": "g", "parentId": null }],
        "groups": [{ "id": "g", "name": "Shop" }], "edges": [], "tasks": [], "groupRequests": [],
        "messages": { "g": [
            { "id": "m", "senderId": "a", "text": "Done" },
            { "id": "n", "recipientId": "a", "text": "Go" },
        ] },
        "events": [{ "id": "e", "agentId": "a" }],
    });
    edits::delete_agent(&mut doc, "a", &[], &[]);
    edits::restore_agent(&mut doc, "a");
    let id = text(&list(&doc, "agents")[0], "id").to_owned();
    assert_eq!(doc["messages"]["g"][0]["senderId"], id.as_str());
    assert_eq!(doc["messages"]["g"][1]["recipientId"], id.as_str());
    assert_eq!(doc["events"][0]["agentId"], id.as_str());
}

#[test]
fn an_agent_whose_hour_is_over_does_not_come_back() {
    let mut doc = json!({
        "agents": [{ "id": "a", "name": "Leo" }],
        "groups": [], "edges": [], "tasks": [], "groupRequests": [], "messages": {},
    });
    edits::delete_agent(&mut doc, "a", &["t".into()], &[]);
    edits::end_agent_undo(&mut doc, "a");
    assert_eq!(edits::restore_agent(&mut doc, "a"), None);
    assert!(list(&doc, "agents").is_empty());
    let deleted = &list(&doc, "deletedAgents")[0];
    let ago = now_ms() - document::millis(text(deleted, "deletedAt")).unwrap();
    assert!(ago < 2 * 60 * 60 * 1_000, "{deleted}");
}

fn list_mut_agents(doc: &mut Value) -> &mut Vec<Value> {
    document::list_mut(doc, "agents").unwrap()
}

#[test]
fn command_ids_are_version_4_uuids() {
    let id = command_id();
    assert_eq!(id.len(), 36);
    assert_eq!(id.as_bytes()[14], b'4');
    assert!(matches!(id.as_bytes()[19], b'8' | b'9' | b'a' | b'b'));
    assert_ne!(id, command_id());
}

type Reply<T> = Pin<Box<dyn Future<Output = Result<T, RpcError>> + Send>>;

/// A server whose document another client changes before the first save arrives.
pub struct Server {
    doc: Mutex<(Value, u64)>,
    raced: Mutex<bool>,
    listed: Mutex<usize>,
    refuses: Mutex<bool>,
    /// Carries the answers, for as long as the server is there.
    runtime: tokio::runtime::Runtime,
}

impl Server {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            doc: Mutex::new((doc(), 1)),
            raced: Mutex::new(false),
            listed: Mutex::new(0),
            refuses: Mutex::new(false),
            runtime: tokio::runtime::Builder::new_current_thread()
                .build()
                .unwrap(),
        })
    }

    pub fn refuse(&self, refuses: bool) {
        *self.refuses.lock().unwrap() = refuses;
    }

    pub fn has_agent(&self, name: &str) -> bool {
        let doc = self.doc.lock().unwrap();
        let agents = doc.0["agents"].as_array().unwrap();
        agents.iter().any(|agent| text(agent, "name") == name)
    }
}

impl EnvironmentTransport for Server {
    fn status(&self) -> ConnectionStatus {
        ConnectionStatus::Connected
    }
    fn server_config(&self) -> Option<Arc<Value>> {
        None
    }
    fn call(&self, method: String, payload: Value) -> Reply<Value> {
        let mut doc = self.doc.lock().unwrap();
        *self.listed.lock().unwrap() += usize::from(method == "marketplace.list");
        let refuses = *self.refuses.lock().unwrap();
        let answer = if method == "teamWorkspace.save" && refuses {
            Err(RpcError::Fail(json!({ "message": "The disk is full." })))
        } else if method == "teamWorkspace.save" {
            let mut raced = self.raced.lock().unwrap();
            if !*raced {
                *raced = true;
                doc.0["groups"][0]["name"] = json!("Renamed elsewhere");
                doc.1 += 1;
            }
            if payload["revision"] == json!(doc.1) {
                doc.0 = serde_json::from_str(payload["state"].as_str().unwrap()).unwrap();
                doc.1 += 1;
                Ok(json!({ "updatedAt": null, "revision": doc.1 }))
            } else {
                Err(RpcError::Fail(
                    json!({ "message": "The workspace has a newer revision." }),
                ))
            }
        } else {
            Ok(json!({ "state": doc.0.to_string(), "updatedAt": null, "revision": doc.1 }))
        };
        Box::pin(async move { answer })
    }
    fn subscribe(&self, _: String, _: Value) -> Reply<RpcStream> {
        Box::pin(async { Err(RpcError::Disconnected) })
    }
}

/// The workspace of a project that [`Server`] holds.
pub fn open_on_server(cx: &mut TestAppContext) -> (Arc<Server>, Entity<Workspace>) {
    let server = Server::new();
    let data = Data::new(server.runtime.handle(), || {});
    data.add_transport(LOCAL_ENVIRONMENT, server.clone(), None);
    cx.update(|cx| cx.set_global(Live::with_data(Arc::new(data))));
    let workspace = cx.update(Workspace::shared);
    workspace.update(cx, |workspace, cx| {
        workspace.connected = true;
        workspace.open_project(
            Some(Project {
                id: "project-app".into(),
                title: "Example shop".into(),
                root: "/work/example-shop".into(),
            }),
            cx,
        );
    });
    cx.run_until_parked();
    workspace.update(cx, |workspace, _| {
        workspace.providers = super::super::recorded_workspace().providers;
    });
    (server, workspace)
}

#[gpui_kit::test]
fn an_edit_is_saved_on_top_of_a_newer_document(cx: &mut TestAppContext) {
    let (server, workspace) = open_on_server(cx);
    workspace.update(cx, |workspace, cx| {
        assert_eq!(*workspace.phase(), Phase::Ready);
        workspace.update_agent("leo", json!({ "role": "API developer" }), cx);
        workspace.save_now(cx);
    });
    cx.run_until_parked();
    let saved = server.doc.lock().unwrap().0.clone();
    assert_eq!(
        text(document::agent(&saved, "leo").unwrap(), "role"),
        "API developer"
    );
    assert_eq!(text(&saved["groups"][0], "name"), "Renamed elsewhere");
    workspace.read_with(cx, |workspace, cx| {
        assert!(workspace.save_error().is_none());
        assert!(!workspace.is_saving(cx));
    });
}

#[gpui_kit::test]
fn coming_back_reads_the_installed_skills_again(cx: &mut TestAppContext) {
    let server = Server::new();
    let data = Data::new(server.runtime.handle(), || {});
    data.add_transport(LOCAL_ENVIRONMENT, server.clone(), None);
    cx.update(|cx| cx.set_global(Live::with_data(Arc::new(data))));
    let workspace = cx.update(Workspace::shared);
    let listed = || *server.listed.lock().unwrap();

    // A page that never showed them does not ask for them.
    workspace.update(cx, Workspace::refresh);
    cx.run_until_parked();
    assert_eq!(listed(), 0);

    workspace.update(cx, Workspace::load_catalog);
    cx.run_until_parked();
    workspace.update(cx, Workspace::refresh);
    cx.run_until_parked();
    assert_eq!(listed(), 2);
}
