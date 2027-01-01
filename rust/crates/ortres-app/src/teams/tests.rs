use std::pin::Pin;
use std::sync::Mutex;

use core::prelude::v1::test;
use ortres_client::connection::RpcStream;
use ortres_client::store::{ShellSnapshot, ShellState, ShellStatus};

use ortres_shared::team_runtime::runtime::{Call, StartTurn};
use ortres_shared::team_runtime::state::iso;

use super::*;
use crate::data::{Data, EnvironmentTransport, LOCAL_ENVIRONMENT};
use crate::live::commands::DISPATCH_COMMAND;
use crate::screens::agents::workspace::queue::Change;
use crate::screens::agents::workspace::{PageEvent, Workspace, document};

const PROJECT: &str = "p1";
const LAUNCH: &str = "orchestration.launchThread";

type Reply<T> = Pin<Box<dyn Future<Output = Result<T, RpcError>> + Send>>;

fn agent(id: &str, name: &str) -> Value {
    json!({
        "id": id, "name": name, "role": "Developer", "specialization": "", "instructions": "",
        "status": "idle", "progress": 0, "currentTask": "No active task",
        "providerInstanceId": "codex", "providerLabel": "Codex", "model": "gpt-5.5",
        "harness": "Codex", "skills": [], "executionMode": "supervised", "parentId": null,
        "groupId": "shop", "x": 0, "y": 0,
    })
}

fn team() -> Value {
    json!({
        "version": 1, "projectId": PROJECT, "stopAllPausesCleared": true,
        "agents": [agent("mia", "Mia"), agent("leo", "Leo")],
        "groups": [{ "id": "shop", "name": "Shop", "deputyId": "mia" }],
        "edges": [], "tasks": [], "messages": {}, "groupRequests": [], "events": [],
        "updatedAt": "2026-12-30T10:00:00.000Z",
    })
}

struct Held {
    status: ConnectionStatus,
    doc: Value,
    revision: u64,
    /// The client that runs each request.
    leases: HashMap<String, String>,
    /// The commands that arrived, also those whose answer got lost.
    commands: Vec<(String, Value)>,
    loses_answers: bool,
    has_shell: bool,
    threads: Vec<Value>,
    is_git: bool,
}

struct Server(Mutex<Held>);

impl Server {
    fn start(doc: Value, cx: &mut TestAppContext) -> Arc<Self> {
        let server = Arc::new(Self(Mutex::new(Held {
            status: ConnectionStatus::Connected,
            doc,
            revision: 1,
            leases: HashMap::new(),
            commands: Vec::new(),
            loses_answers: false,
            has_shell: false,
            threads: Vec::new(),
            is_git: false,
        })));
        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        let data = Data::new(runtime.handle(), || {});
        data.add_transport(LOCAL_ENVIRONMENT, server.clone(), None);
        cx.update(|cx| cx.set_global(Live::with_data(Arc::new(data))));
        server
    }

    fn launches(&self) -> Vec<Value> {
        let held = self.0.lock().unwrap();
        let launches = held.commands.iter().filter(|(method, _)| method == LAUNCH);
        launches.map(|(_, payload)| payload.clone()).collect()
    }

    fn requests(&self) -> Vec<Value> {
        list(&self.0.lock().unwrap().doc, "groupRequests").to_vec()
    }

    fn set_status(&self, status: ConnectionStatus, cx: &mut TestAppContext) {
        self.0.lock().unwrap().status = status;
        cx.update(|cx| cx.update_global(|_: &mut Live, _| {}));
        cx.run_until_parked();
    }
}

impl EnvironmentTransport for Server {
    fn status(&self) -> ConnectionStatus {
        self.0.lock().unwrap().status.clone()
    }
    fn shell(&self) -> Option<Arc<ShellState>> {
        let project = json!({ "id": PROJECT, "title": "Shop", "workspaceRoot": "/shop" });
        let held = self.0.lock().unwrap();
        let threads = held.threads.iter().cloned().map(Row::from).collect();
        held.has_shell.then(|| {
            Arc::new(ShellState {
                snapshot: Some(ShellSnapshot {
                    projects: Arc::new(vec![Row::from(project)]),
                    threads: Arc::new(threads),
                    ..ShellSnapshot::default()
                }),
                status: ShellStatus::Live,
                error: None,
            })
        })
    }
    fn call(&self, method: String, payload: Value) -> Reply<Value> {
        let mut held = self.0.lock().unwrap();
        let revision = held.revision.to_string();
        let answer = match method.as_str() {
            "teamWorkspace.get" => {
                Ok(json!({ "state": held.doc.to_string(), "revision": revision }))
            }
            "teamWorkspace.save" if payload["revision"] == revision.as_str() => {
                held.doc = serde_json::from_str(text(&payload, "state")).unwrap();
                held.revision += 1;
                Ok(json!({ "revision": held.revision.to_string() }))
            }
            "teamWorkspace.save" => Err(RpcError::Fail(
                json!({ "message": "The team workspace has a newer revision." }),
            )),
            "teamWorkspace.claimRequest" => {
                let client = text(&payload, "clientId").to_owned();
                let request = text(&payload, "requestId").to_owned();
                let holder = held.leases.entry(request).or_insert_with(|| client.clone());
                Ok(json!({ "claimed": *holder == client }))
            }
            "agentProfiles.create" => {
                let name = payload["name"].clone();
                Ok(json!({ "profile": { "id": "p9", "name": name } }))
            }
            "vcs.refreshStatus" => Ok(json!({ "isRepo": held.is_git })),
            LAUNCH | DISPATCH_COMMAND | "vcs.removeWorktree" => {
                let lost = held.loses_answers;
                held.commands.push((method, payload));
                if lost {
                    Err(RpcError::Disconnected)
                } else {
                    Ok(json!({}))
                }
            }
            _ => Ok(json!({})),
        };
        Box::pin(async move { answer })
    }
    fn subscribe(&self, _: String, _: Value) -> Reply<RpcStream> {
        Box::pin(async { Err(RpcError::Disconnected) })
    }
}

fn open(cx: &mut TestAppContext) -> Entity<Teams> {
    let teams = cx.update(|cx| cx.new(Teams::new));
    teams.update(cx, |teams, cx| teams.open(PROJECT, "/shop", cx));
    cx.run_until_parked();
    assert!(teams.read_with(cx, |teams, _| teams.runs(PROJECT)));
    teams
}

fn say(teams: &Entity<Teams>, words: &str, cx: &mut TestAppContext) {
    teams.update(cx, |teams, cx| {
        teams.act(
            PROJECT,
            |runtime, now| runtime.say("shop", "mia", words, now),
            cx,
        );
    });
    cx.run_until_parked();
}

#[gpui_kit::test]
fn two_apps_on_one_server_start_a_message_once(cx: &mut TestAppContext) {
    let server = Server::start(team(), cx);
    let first = open(cx);
    say(&first, "Fix the login", cx);
    let launches = server.launches();
    assert_eq!(launches.len(), 1);
    assert!(text(&launches[0]["initialMessage"], "text").contains("Fix the login"));
    assert_eq!(text(&launches[0], "projectId"), PROJECT);

    let second = open(cx);
    for _ in 0..5 {
        cx.executor().advance_clock(REFRESH);
        cx.run_until_parked();
    }
    assert_eq!(server.launches().len(), 1);
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(text(&requests[0], "status"), "running");
    second.read_with(cx, |teams, _| {
        let doc = teams.document(PROJECT).unwrap();
        assert_eq!(list(&doc, "groupRequests").len(), 1);
    });
}

#[gpui_kit::test]
fn a_command_whose_answer_got_lost_goes_again_as_the_same_command(cx: &mut TestAppContext) {
    let server = Server::start(team(), cx);
    let teams = open(cx);
    server.0.lock().unwrap().loses_answers = true;
    say(&teams, "Fix the login", cx);
    assert_eq!(server.launches().len(), 1);
    server.set_status(ConnectionStatus::Disconnected, cx);
    server.0.lock().unwrap().loses_answers = false;
    server.set_status(ConnectionStatus::Connected, cx);
    let launches = server.launches();
    assert_eq!(launches.len(), 2);
    assert!(!text(&launches[0], "commandId").is_empty());
    assert_eq!(launches[0], launches[1]);
    assert_eq!(text(&server.requests()[0], "status"), "running");
}

#[gpui_kit::test]
fn a_project_with_a_team_runs_without_a_page(cx: &mut TestAppContext) {
    let server = Server::start(team(), cx);
    server.0.lock().unwrap().has_shell = true;
    let teams = cx.update(|cx| cx.new(Teams::new));
    cx.run_until_parked();
    assert!(teams.read_with(cx, |teams, _| teams.runs(PROJECT)));
}

#[gpui_kit::test]
fn a_project_without_agents_is_left_alone(cx: &mut TestAppContext) {
    let server = Server::start(document::empty(PROJECT), cx);
    server.0.lock().unwrap().has_shell = true;
    let teams = cx.update(|cx| cx.new(Teams::new));
    cx.run_until_parked();
    assert!(!teams.read_with(cx, |teams, _| teams.runs(PROJECT)));
    assert_eq!(server.0.lock().unwrap().revision, 1);
}

#[gpui_kit::test]
fn a_document_that_cannot_be_read_is_never_saved_over(cx: &mut TestAppContext) {
    let server = Server::start(json!({ "version": 1 }), cx);
    let teams = cx.update(|cx| cx.new(Teams::new));
    let heard = Arc::new(Mutex::new(Vec::new()));
    let told = Arc::clone(&heard);
    let _hears = cx.update(|cx| {
        cx.subscribe(&teams, move |_, event: &TeamEvent, _| {
            told.lock().unwrap().push(event.clone());
        })
    });
    teams.update(cx, |teams, cx| {
        teams.open(PROJECT, "/shop", cx);
        assert!(!teams.edit(PROJECT, |doc| doc["agents"] = json!([]), cx));
    });
    cx.run_until_parked();
    assert_eq!(
        *heard.lock().unwrap(),
        [TeamEvent::Unread {
            project_id: PROJECT.into(),
            error: None,
        }]
    );
    assert_eq!(server.0.lock().unwrap().revision, 1);
}

#[gpui_kit::test]
fn an_edit_of_a_page_keeps_what_the_app_does_not_know(cx: &mut TestAppContext) {
    let mut doc = team();
    doc["future"] = json!({ "kept": true });
    let server = Server::start(doc, cx);
    let teams = open(cx);
    teams.update(cx, |teams, cx| {
        assert!(teams.edit(
            PROJECT,
            |doc| doc["agents"][1]["role"] = json!("Tester"),
            cx
        ));
        assert!(teams.has_unsaved(PROJECT));
        teams.act(PROJECT, Runtime::flush, cx);
    });
    cx.run_until_parked();
    let held = server.0.lock().unwrap();
    assert_eq!(held.doc["agents"][1]["role"], "Tester");
    assert_eq!(held.doc["future"]["kept"], true);
    assert!(!teams.read_with(cx, |teams, _| teams.has_unsaved(PROJECT)));
}

/// A session of this project that is `minutes` old.
fn session(id: &str, minutes: i64) -> Value {
    json!({
        "id": id, "projectId": PROJECT, "title": id, "tags": [calls::SESSION_TAG],
        "createdAt": iso(now_ms() - minutes * 60_000), "archivedAt": null,
        "worktreePath": format!("/trees/{id}"),
    })
}

#[gpui_kit::test]
fn sessions_that_members_left_are_archived(cx: &mut TestAppContext) {
    let mut doc = team();
    doc["agents"][1]["threadId"] = json!("now");
    doc["agents"][1]["sessionTagged"] = json!(true);
    doc["agents"][1]["pastSessions"] =
        json!([{ "threadId": "before", "task": "Draw", "endedAt": "2026-12-30T10:00:00.000Z" }]);
    let server = Server::start(doc, cx);
    {
        let mut held = server.0.lock().unwrap();
        held.has_shell = true;
        held.threads = vec![
            session("now", 90),
            session("before", 90),
            session("nobody", 90),
            session("fresh", 1),
        ];
    }
    let teams = open(cx);
    let archived: HashSet<String> = {
        let held = server.0.lock().unwrap();
        let commands = held.commands.iter().map(|(_, command)| command);
        commands
            .inspect(|command| assert_eq!(text(command, "type"), "thread.archive"))
            .map(|command| text(command, "threadId").to_owned())
            .collect()
    };
    assert_eq!(archived, ["before", "nobody"].map(str::to_owned).into());
    assert_eq!(server.0.lock().unwrap().commands.len(), 2);
    teams.read_with(cx, |teams, _| {
        let doc = teams.document(PROJECT).unwrap();
        assert!(!text(&doc["agents"][1]["pastSessions"][0], "archivedAt").is_empty());
    });
}

#[gpui_kit::test]
fn the_worktrees_of_a_team_that_is_gone_are_removed(cx: &mut TestAppContext) {
    let mut doc = team();
    doc["groups"][0]["deletedAt"] = json!("2026-12-30T10:00:00.000Z");
    doc["agents"][0]["threadId"] = json!("mia");
    doc["agents"][1]["threadId"] = json!("leo");
    let server = Server::start(doc, cx);
    {
        let mut held = server.0.lock().unwrap();
        held.has_shell = true;
        held.is_git = true;
        held.threads = vec![session("mia", 1), session("leo", 1)];
    }
    let teams = open(cx);
    teams.read_with(cx, |teams, _| {
        assert!(list(&teams.document(PROJECT).unwrap(), "groups").is_empty());
    });
    let held = server.0.lock().unwrap();
    let removed: Vec<&Value> = held
        .commands
        .iter()
        .filter(|(method, _)| method == "vcs.removeWorktree")
        .map(|(_, payload)| payload)
        .collect();
    // The manager's work belongs to the team's branch, so its folder stays.
    assert_eq!(
        removed,
        [&json!({ "cwd": "/shop", "path": "/trees/leo", "force": false })]
    );
    assert!(held.commands.iter().any(|(_, command)| {
        text(command, "type") == "thread.metadata.update" && text(command, "threadId") == "leo"
    }));
}

#[gpui_kit::test]
fn a_page_adds_and_removes_a_card_and_asks_the_manager(cx: &mut TestAppContext) {
    let server = Server::start(team(), cx);
    server.0.lock().unwrap().has_shell = true;
    let workspace = cx.update(Workspace::shared);
    cx.run_until_parked();
    let tasks = |cx: &mut TestAppContext| {
        workspace.read_with(cx, |workspace, _| list(workspace.doc(), "tasks").to_vec())
    };
    let change = |change: Change, cx: &mut TestAppContext| {
        workspace.update(cx, |workspace, cx| {
            workspace.change_queue("shop", &change, cx);
            workspace.save_now(cx);
        });
        cx.run_until_parked();
    };
    let add = Change::Add {
        task: "Write the help page".into(),
        member: None,
        urgent: true,
    };
    change(add, cx);
    let added = tasks(cx);
    assert_eq!(added.len(), 1);
    assert_eq!(added[0]["queue"]["urgent"], true);
    assert_eq!(list(&server.0.lock().unwrap().doc, "tasks").len(), 1);
    let remove = Change::Remove {
        task: text(&added[0], "id").into(),
    };
    change(remove, cx);
    assert!(tasks(cx).is_empty());

    workspace.update(cx, |workspace, cx| {
        assert!(workspace.ask_for_design("shop", cx));
    });
    cx.run_until_parked();
    let launches = server.launches();
    assert_eq!(launches.len(), 1);
    let asked = text(&launches[0]["initialMessage"], "text");
    assert!(asked.contains("Members: Mia, Leo."));
}

#[gpui_kit::test]
fn a_member_saved_as_a_profile_keeps_it(cx: &mut TestAppContext) {
    let server = Server::start(team(), cx);
    server.0.lock().unwrap().has_shell = true;
    let workspace = cx.update(Workspace::shared);
    cx.run_until_parked();
    let said = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let heard = said.clone();
    cx.update(|cx| {
        cx.subscribe(&workspace, move |_, event: &PageEvent, _| {
            heard.borrow_mut().push(event.clone());
        })
        .detach();
    });
    workspace.update(cx, |workspace, cx| workspace.save_as_profile("leo", cx));
    cx.run_until_parked();
    workspace.read_with(cx, |workspace, _| {
        assert!(!workspace.is_saving_profile());
        let leo = document::agent(workspace.doc(), "leo").unwrap();
        assert_eq!(leo["profileId"], "p9");
    });
    assert!(matches!(
        said.borrow().as_slice(),
        [PageEvent::Done(title, _)] if title == "Saved as agent profile Leo"
    ));
}

#[test]
fn a_message_to_a_busy_member_waits_for_its_turn_to_end() {
    let turn = StartTurn {
        thread_id: "t1".into(),
        message_id: "m2".into(),
        text: "Give it to Quinn".into(),
        instance_id: "codex".into(),
        model: "gpt-5.5".into(),
        effort: None,
        execution_mode: "supervised".into(),
        creates: None,
    };
    let caller = calls::Caller {
        project_id: PROJECT,
        root: "/repo",
        client_id: "app",
    };
    let (method, command) = calls::request(&Call::StartTurn(Box::new(turn)), &caller);

    assert_eq!(method, DISPATCH_COMMAND);
    assert_eq!(
        command["dispatchMode"],
        json!({ "type": "queue_after_active" })
    );
    // An intent would replace the mode and steer the running turn.
    assert!(command.get("deliveryIntent").is_none());
}
