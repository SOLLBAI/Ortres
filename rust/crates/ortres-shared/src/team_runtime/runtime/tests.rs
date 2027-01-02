//! Whole runs of a team against a server that only lives in memory. No provider is started: a
//! test writes itself what each session answers.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use serde_json::{Value, json};

use super::super::state::{State, Task, iso, millis, parse};
use super::super::turn::{BOARD_UPDATED, Item, Run, Said, View};
use super::{Call, CallError, Effect, Facts, Notice, Place, Runtime, Session, StartTurn};

const START: i64 = 1_800_000_000_000;
const LEASE_MS: i64 = 60_000;

fn agent(id: &str, name: &str) -> Value {
    json!({
        "id": id, "name": name, "role": "Developer", "specialization": "", "instructions": "",
        "status": "idle", "progress": 0, "currentTask": "No active task",
        "providerInstanceId": "codex", "providerLabel": "Codex", "model": "gpt-5.5",
        "harness": "Codex", "skills": [], "executionMode": "supervised", "parentId": null,
        "groupId": "shop", "x": 0, "y": 0,
    })
}

/// Mia manages Leo and Ana.
fn team() -> Value {
    json!({
        "version": 1, "projectId": "p1", "stopAllPausesCleared": true,
        "agents": [agent("mia", "Mia"), agent("leo", "Leo"), agent("ana", "Ana")],
        "groups": [{ "id": "shop", "name": "Shop", "deputyId": "mia" }],
        "edges": [], "tasks": [], "messages": {}, "groupRequests": [], "events": [],
        "updatedAt": iso(START),
    })
}

struct Lease {
    client: usize,
    until: i64,
    settled: bool,
}

/// What `team_workspace_service` does with a document and its leases, and a log of the turns.
struct Server {
    now: i64,
    state: Value,
    revision: u64,
    leases: HashMap<String, Lease>,
    turns: Vec<StartTurn>,
    threads: HashMap<String, View>,
    interrupted: Vec<String>,
    removed_folders: HashSet<String>,
    is_git: bool,
    refuses_turns: bool,
    offline: bool,
    /// The deleted agents are brought back elsewhere while the next chat is deleted.
    restores_on_delete: bool,
    clients: Vec<Runtime>,
    /// How many apps were closed, so that a new one is not taken for one of them.
    closed: usize,
    calls: Vec<Call>,
    notices: Vec<Notice>,
    ids: Rc<Cell<u32>>,
}

impl Server {
    fn new(state: Value) -> Self {
        Self {
            now: START,
            state,
            revision: 1,
            leases: HashMap::new(),
            turns: Vec::new(),
            threads: HashMap::new(),
            interrupted: Vec::new(),
            removed_folders: HashSet::new(),
            is_git: false,
            refuses_turns: false,
            offline: false,
            restores_on_delete: false,
            clients: Vec::new(),
            closed: 0,
            calls: Vec::new(),
            notices: Vec::new(),
            ids: Rc::default(),
        }
    }

    /// Opens one more app on the project.
    fn open(&mut self) -> Runtime {
        let ids = Rc::clone(&self.ids);
        let runtime = Runtime::new("p1", "/shop", self.now, move || {
            ids.set(ids.get() + 1);
            format!("{:08x}", ids.get())
        });
        self.clients.push(runtime.clone());
        runtime.open(self.now);
        self.run();
        assert!(runtime.is_ready());
        runtime
    }

    fn close_all(&mut self) {
        self.closed += self.clients.len();
        self.clients.clear();
    }

    fn answer(&mut self, client: usize, call: Call) -> Result<Value, CallError> {
        let client = self.closed + client;
        self.calls.push(call.clone());
        let refused = |message: &str| {
            Err(CallError {
                message: message.into(),
                workflow_locked: false,
            })
        };
        if self.offline {
            return refused("The connection closed.");
        }
        match call {
            Call::Load => Ok(
                json!({ "state": self.state.to_string(), "revision": self.revision.to_string() }),
            ),
            Call::Save { state, revision } => {
                if revision != Some(json!(self.revision.to_string())) {
                    return refused("The team workspace has a newer revision.");
                }
                self.keep(&state);
                Ok(json!({ "revision": self.revision.to_string() }))
            }
            Call::Claim { request_id } => {
                let free = self.leases.get(&request_id).is_none_or(|lease| {
                    !lease.settled && (lease.client == client || lease.until <= self.now)
                });
                if free {
                    let lease = Lease {
                        client,
                        until: self.now + LEASE_MS,
                        settled: false,
                    };
                    self.leases.insert(request_id, lease);
                }
                Ok(json!({ "claimed": free }))
            }
            Call::Release {
                request_id,
                settled,
            } => {
                if let Some(lease) = self.leases.get_mut(&request_id)
                    && lease.client == client
                {
                    lease.settled = settled;
                }
                Ok(Value::Null)
            }
            Call::StartTurn(turn) => {
                if self.refuses_turns {
                    return refused("No such model.");
                }
                let view = self.threads.entry(turn.thread_id.clone()).or_default();
                view.runs.push(Run {
                    id: format!("run-{}", turn.message_id),
                    user_message_id: turn.message_id.clone(),
                    status: "running".into(),
                    started_at: Some(iso(self.now)),
                    ..Run::default()
                });
                self.turns.push(*turn);
                Ok(Value::Null)
            }
            Call::Interrupt { thread_id, .. } => {
                self.interrupted.push(thread_id);
                Ok(Value::Null)
            }
            Call::GitStatus { folder } => Ok(json!({
                "isRepo": self.is_git && !self.removed_folders.contains(&folder),
                "refName": "main",
                "hasWorkingTreeChanges": false,
            })),
            Call::NewWorktree { branch } => Ok(json!({
                "worktree": { "path": format!("/trees/{branch}"), "refName": branch },
            })),
            Call::DeleteThread { .. } if std::mem::take(&mut self.restores_on_delete) => {
                self.state["deletedAgents"] = json!([]);
                self.revision += 1;
                Ok(Value::Null)
            }
            _ => Ok(Value::Null),
        }
    }

    /// Saves a document as the server does: conversations it leaves out stay, and messages join.
    fn keep(&mut self, state: &str) {
        let mut saved: Value = serde_json::from_str(state).unwrap();
        let mut logs = self.state["messages"].clone();
        for (id, log) in saved["messages"].as_object().unwrap() {
            let held = logs[id].as_array().cloned().unwrap_or_default();
            let new = log.as_array().unwrap();
            let is_new = |message: &Value| new.iter().any(|it| it["id"] == message["id"]);
            let mut joined: Vec<Value> = held.into_iter().filter(|it| !is_new(it)).collect();
            joined.extend(new.iter().cloned());
            joined.sort_by_key(|message| millis(message["at"].as_str().unwrap()));
            logs[id] = json!(joined);
        }
        saved["messages"] = logs;
        self.state = saved;
        self.revision += 1;
    }

    /// Carries out what the apps ask for until none asks for more.
    fn run(&mut self) {
        loop {
            let mut asked = Vec::new();
            for (client, runtime) in self.clients.iter().enumerate() {
                for effect in runtime.take_effects() {
                    asked.push((client, effect));
                }
            }
            if asked.is_empty() {
                return;
            }
            for (client, effect) in asked {
                match effect {
                    Effect::Tell(notice) => self.notices.push(notice),
                    Effect::Call(id, call) => {
                        let answer = self.answer(client, call);
                        self.clients[client].answer(id, answer, self.now);
                    }
                }
            }
        }
    }

    /// Lets time pass, with every timer at its own moment.
    fn wait(&mut self, ms: i64) {
        self.run();
        let end = self.now + ms;
        loop {
            let due = self.clients.iter().filter_map(Runtime::next_due).min();
            let Some(due) = due.filter(|due| *due <= end) else {
                break;
            };
            self.now = self.now.max(due);
            for client in &self.clients {
                client.tick(self.now);
            }
            self.run();
        }
        self.now = end;
    }

    fn show(&mut self, thread_id: &str) {
        for client in &self.clients {
            let session = Session {
                view: self.threads[thread_id].clone(),
                ..Session::default()
            };
            client.session(thread_id, session, self.now);
        }
        self.run();
    }

    /// The turn of the newest run of this agent's session.
    fn turn_of(&self, client: usize, agent: &str) -> StartTurn {
        let thread = self.clients[client]
            .read(|state| state.agent(agent).unwrap().thread_id.clone())
            .unwrap();
        let mut turns = self.turns.iter();
        turns
            .rfind(|turn| turn.thread_id == thread)
            .unwrap()
            .clone()
    }

    /// Ends the newest run of an agent, with its answer and its `team_send` messages.
    fn end(&mut self, agent: &str, status: &str, text: &str, sends: &[&str]) {
        let turn = self.turn_of(0, agent);
        let view = self.threads.get_mut(&turn.thread_id).unwrap();
        let run = view.runs.last_mut().unwrap();
        run.status = status.into();
        let run_id = Some(run.id.clone());
        for message in sends {
            view.turn_items.push(Item {
                run_id: run_id.clone(),
                kind: "dynamic_tool".into(),
                status: "completed".into(),
                tool_name: "team_send".into(),
                input: json!({ "message": message }),
                ..Item::default()
            });
        }
        view.messages.push(Said {
            run_id,
            role: "assistant".into(),
            text: text.into(),
            streaming: false,
        });
        self.now += 1_000;
        self.show(&turn.thread_id);
    }

    fn saved(&self) -> State {
        parse(&self.state.to_string(), "p1").unwrap()
    }
}

fn told(state: &State) -> Vec<String> {
    state
        .log("shop")
        .iter()
        .map(|message| super::super::words::shown(&message.text).to_owned())
        .collect()
}

#[test]
fn a_message_is_handed_on_done_and_reported_to_the_manager() {
    let mut server = Server::new(team());
    let app = server.open();
    app.say("shop", "mia", "Fix the login", server.now);
    server.run();
    assert_eq!(server.turns.len(), 1);
    let first = &server.turns[0];
    assert!(first.text.contains("Fix the login"));
    assert_eq!(first.execution_mode, "supervised");
    let new = first.creates.as_ref().unwrap();
    assert_eq!(
        (new.title.as_str(), &new.place),
        ("Shop · Mia", &Place::ProjectFolder)
    );
    // The server gives a session its team tools only once the saved team names its thread.
    let started = server
        .calls
        .iter()
        .position(|call| matches!(call, Call::StartTurn(_)));
    let saved = server.calls.iter().position(
        |call| matches!(call, Call::Save { state, .. } if state.contains(&first.thread_id)),
    );
    assert!(saved.unwrap() < started.unwrap());

    server.end(
        "mia",
        "completed",
        "Leo is on it.",
        &["@Leo: Fix the login form"],
    );
    assert_eq!(server.turns.len(), 2);
    let handed = server.turn_of(0, "leo");
    assert!(handed.text.contains("Fix the login form"));
    let working = server.clients[0].read(|state| state.is_busy("leo") && !state.is_busy("mia"));
    assert!(working);

    server.end("leo", "completed", "Fixed and tested.", &[]);
    assert_eq!(server.turns.len(), 3);
    let report = server.turn_of(0, "mia");
    assert!(report.text.contains("Fixed and tested."));
    assert_eq!(report.creates, None);

    server.end("mia", "completed", "The login works again.", &[]);
    assert_eq!(server.turns.len(), 3);
    let done = server.saved();
    assert!(done.tasks.iter().all(|task| task.status == "completed"));
    assert!(
        done.group_requests
            .iter()
            .all(|request| request.status == "done")
    );
    let chat = told(&done);
    assert!(chat.iter().any(|text| text == "Fixed and tested."));
    assert!(chat.iter().any(|text| text == "The login works again."));
    assert!(server.interrupted.is_empty());
}

#[test]
fn cards_made_and_handed_out_in_one_turn_go_out_and_the_chat_shows_the_message_once() {
    let mut server = Server::new(team());
    let app = server.open();
    app.say("shop", "mia", "Fix both issues", server.now);
    server.run();
    let turn = server.turn_of(0, "mia");
    let view = server.threads.get_mut(&turn.thread_id).unwrap();
    let call = |tool: &str, input: Value, output: Value| Item {
        run_id: view.runs.last().map(|run| run.id.clone()),
        kind: "dynamic_tool".into(),
        status: "completed".into(),
        tool_name: tool.into(),
        input,
        output,
        ..Item::default()
    };
    let message = "General rules: one branch each.\n\n@Leo: card #7 first\n@Ana: card #8 first";
    let calls = [
        call(
            "team_queue_add",
            json!({ "tasks": [
                { "key": "a", "task": "The long words of issue A" },
                { "key": "b", "task": "The long words of issue B" },
                { "key": "c", "task": "The long words of issue C" },
            ] }),
            json!({ "message": "Cards #7 to #9. \"a\" is card #7." }),
        ),
        call(
            "team_send",
            json!({ "message": message, "tasks": [
                { "card": 7, "to": "Leo" }, { "card": 8, "to": "Ana" },
            ] }),
            Value::Null,
        ),
    ];
    view.turn_items.extend(calls);
    server.end("mia", "completed", "Both are on it.", &[]);

    let leo = server.turn_of(0, "leo").text;
    assert!(leo.contains("The long words of issue A") && leo.contains("General rules"));
    assert!(
        server
            .turn_of(0, "ana")
            .text
            .contains("The long words of issue B")
    );
    let state = server.saved();
    let in_chat: Vec<&str> = state
        .log("shop")
        .iter()
        .filter(|post| post.visibility.as_deref() != Some("session"))
        .map(|post| post.text.as_str())
        .collect();
    let times = |words: &str| in_chat.iter().filter(|text| text.contains(words)).count();
    assert_eq!(times("General rules"), 1);
    assert_eq!(times("The long words"), 0);
    assert_eq!(times("Not handed out"), 0);
    assert!(in_chat.contains(&"@Leo card #7") && in_chat.contains(&"@Ana card #8"));
    let posts = state.log("shop");
    let grouped: Vec<_> = posts
        .iter()
        .filter(|post| !post.team_send_assignments.is_empty())
        .collect();
    assert_eq!(grouped.len(), 1);
    assert_eq!(grouped[0].text, message);
    assert_eq!(
        grouped[0]
            .team_send_assignments
            .iter()
            .map(|assignment| (
                assignment.name.as_str(),
                assignment.card,
                assignment.title.as_str()
            ))
            .collect::<Vec<_>>(),
        [
            ("Leo", Some(7), "The long words of issue A"),
            ("Ana", Some(8), "The long words of issue B")
        ]
    );
    for assignment in &grouped[0].team_send_assignments {
        assert!(posts.iter().any(|post| {
            post.handoff_task_id.as_deref() == Some(assignment.task_id.as_str())
                && post.text.starts_with(&format!("@{}", assignment.name))
        }));
    }

    // A card handed out alone shows what was written with it, not the words of the card.
    server.end("leo", "completed", "A is fixed.", &[]);
    server.end("ana", "completed", "B is fixed.", &[]);
    server.wait(60_000);
    assert_eq!(server.turns.len(), 4);
    let turn = server.turn_of(0, "mia");
    let view = server.threads.get_mut(&turn.thread_id).unwrap();
    view.turn_items.push(Item {
        run_id: view.runs.last().map(|run| run.id.clone()),
        kind: "dynamic_tool".into(),
        status: "completed".into(),
        tool_name: "team_send".into(),
        input: json!({ "message": "This one next", "tasks": [{ "card": 9, "to": "Leo" }] }),
        ..Item::default()
    });
    server.end("mia", "completed", "Leo goes on.", &[]);
    assert!(
        server
            .turn_of(0, "leo")
            .text
            .contains("The long words of issue C")
    );
    server.wait(60_000);
    let state = server.saved();
    let chat: Vec<&str> = state
        .log("shop")
        .iter()
        .map(|post| post.text.as_str())
        .collect();
    assert!(chat.contains(&"@Leo card #9: This one next"), "{chat:#?}");
}

#[test]
fn two_apps_send_one_waiting_message_once() {
    let mut state = team();
    state["groups"][0]["replyDelaySeconds"] = json!(5);
    let mut server = Server::new(state);
    let (one, two) = (server.open(), server.open());
    one.say("shop", "mia", "Fix the login", server.now);
    one.say("shop", "mia", "And the logout", server.now);
    server.wait(2_000);
    assert!(server.turns.is_empty());
    two.refresh(server.now);
    server.run();
    assert_eq!(two.read(|state| state.log("shop").len()), 2);

    // Both let the message go in the same moment.
    one.send_now("shop", server.now);
    two.send_now("shop", server.now);
    server.run();
    server.wait(30_000);
    assert_eq!(server.turns.len(), 1);
    assert!(server.turns[0].text.contains("And the logout"));
    assert_eq!(server.saved().group_requests.len(), 1);
}

#[test]
fn two_apps_that_watch_one_run_post_one_answer_and_hand_its_work_on_once() {
    let mut server = Server::new(team());
    let (one, two) = (server.open(), server.open());
    one.say("shop", "mia", "Fix the login", server.now);
    server.wait(6_000);
    two.refresh(server.now);
    server.run();
    assert!(two.read(|state| state.is_busy("mia")));
    // The second app works with the team as well.
    two.send_now("shop", server.now);
    server.run();
    server.end(
        "mia",
        "completed",
        "Leo is on it.",
        &["@Leo: Fix the login form"],
    );
    server.wait(6_000);
    two.refresh(server.now);
    server.run();
    let of_leo = |turns: &[StartTurn]| {
        let texts = turns.iter().map(|turn| &turn.text);
        texts
            .filter(|text| text.contains("Fix the login form"))
            .count()
    };
    assert_eq!(of_leo(&server.turns), 1);
    assert_eq!(server.turns.len(), 2);
    server.end("leo", "completed", "Fixed and tested.", &[]);
    server.wait(120_000);
    assert_eq!(server.turns.len(), 3);
    let chat = told(&server.saved());
    assert_eq!(
        chat.iter()
            .filter(|text| *text == "Fixed and tested.")
            .count(),
        1
    );
    one.refresh(server.now);
    two.refresh(server.now);
    server.run();
    let view =
        |app: &Runtime| app.read(|state| (state.tasks.clone(), state.group_requests.clone()));
    assert_eq!(view(&one), view(&two));
}

#[test]
fn another_app_settles_a_run_whose_app_was_closed() {
    let mut server = Server::new(team());
    let one = server.open();
    one.say("shop", "mia", "Fix the login", server.now);
    server.wait(6_000);
    let turn = server.turn_of(0, "mia");
    server.close_all();
    let two = server.open();
    server.end("mia", "completed", "All good.", &[]);
    // The lease of the closed app still runs.
    assert!(two.read(|state| state.is_busy("mia")));
    server.wait(LEASE_MS + 21_000);
    assert!(!two.read(|state| state.is_busy("mia")));
    assert!(told(&server.saved()).contains(&"All good.".to_owned()));
    assert_eq!(server.turns, [turn]);
}

#[test]
fn an_older_copy_saved_over_the_document_brings_no_ended_turn_back() {
    let mut server = Server::new(team());
    let app = server.open();
    app.say("shop", "mia", "Fix the login", server.now);
    server.wait(6_000);
    let old = server.state.to_string();
    server.end("mia", "completed", "All good.", &[]);
    server.wait(6_000);
    // The web app saves every request and task as it knows them.
    server.keep(&old);
    app.refresh(server.now);
    server.wait(6_000);
    assert!(!app.read(|state| state.is_busy("mia")));
    assert_eq!(server.saved().group_requests[0].status, "done");
    assert_eq!(server.turns.len(), 1);
}

#[test]
fn a_run_here_outlives_an_older_copy_that_does_not_know_it() {
    let mut server = Server::new(team());
    let app = server.open();
    let old = server.state.to_string();
    app.say("shop", "mia", "Fix the login", server.now);
    server.wait(6_000);
    server.keep(&old);
    app.refresh(server.now);
    server.wait(6_000);
    assert!(server.saved().is_busy("mia"));
    server.end("mia", "completed", "All good.", &[]);
    server.wait(6_000);
    assert!(told(&server.saved()).contains(&"All good.".to_owned()));
}

#[test]
fn a_change_made_elsewhere_stays_when_this_app_saves() {
    let mut server = Server::new(team());
    let app = server.open();
    let mut theirs = server.state.clone();
    theirs["groups"][0]["name"] = json!("Store");
    theirs["agents"][1]["role"] = json!("Designer");
    server.keep(&theirs.to_string());
    app.edit(server.now, |state| {
        state.agent_mut("ana").unwrap().role = "Tester".into();
    });
    server.wait(6_000);
    let saved = server.saved();
    let role = |id: &str| saved.agent(id).unwrap().role.clone();
    assert_eq!(saved.groups[0].name, "Store");
    assert_eq!(
        (role("leo").as_str(), role("ana").as_str()),
        ("Designer", "Tester")
    );
}

#[test]
fn a_team_waits_for_the_user_after_the_app_starts() {
    let mut state = team();
    state["tasks"] = json!([{
        "id": "card", "agentId": "mia", "title": "Fix the login", "status": "queued",
        "progress": 0, "startedAt": iso(START), "finishedAt": null, "result": "",
        "assignedBy": "mia", "queue": { "groupId": "shop", "key": "login" },
    }]);
    let mut server = Server::new(state);
    let app = server.open();
    server.wait(120_000);
    assert!(server.turns.is_empty());
    assert!(app.is_held("shop"));
    app.send_now("shop", server.now);
    server.run();
    assert!(!app.is_held("shop"));
    assert_eq!(server.turns.len(), 1);
    assert!(server.turns[0].text.contains("Fix the login"));
}

#[test]
fn stop_all_holds_a_run_until_the_user_continues_it() {
    let mut server = Server::new(team());
    let app = server.open();
    app.say("shop", "mia", "Fix the login", server.now);
    server.run();
    app.stop_team("shop", server.now);
    server.run();
    assert_eq!(server.interrupted.len(), 1);
    server.end("mia", "interrupted", "Half done", &[]);
    let id = app.read(|state| state.group_requests[0].id.clone());
    assert!(app.read(|state| state.group_requests[0].interrupted.is_some()));
    assert!(app.is_held("shop"));
    server.wait(60_000);
    assert_eq!(server.turns.len(), 1);

    app.go_on(&[id], server.now);
    server.run();
    assert_eq!(server.turns.len(), 2);
    assert_eq!(server.turns[1].thread_id, server.turns[0].thread_id);
    server.end("mia", "completed", "Done now.", &[]);
    assert!(app.read(|state| state.group_requests[0].status == "done"));
}

#[test]
fn a_held_run_that_is_dismissed_ends_as_stopped() {
    let mut server = Server::new(team());
    let app = server.open();
    app.say("shop", "mia", "Fix the login", server.now);
    server.run();
    app.stop_team("shop", server.now);
    server.run();
    server.end("mia", "interrupted", "Half done", &[]);
    let id = app.read(|state| state.group_requests[0].id.clone());
    app.dismiss(&id, server.now);
    server.wait(60_000);
    assert_eq!(
        app.read(|state| state.group_requests[0].status.clone()),
        "stopped"
    );
    assert_eq!(server.turns.len(), 1);
}

#[test]
fn a_second_stop_ends_a_run_that_never_reported_its_end() {
    let mut server = Server::new(team());
    let app = server.open();
    app.say("shop", "mia", "Fix the login", server.now);
    server.run();
    let id = app.read(|state| state.group_requests[0].id.clone());
    app.stop(&id, server.now);
    server.run();
    assert!(app.read(|state| state.is_busy("mia")));
    app.stop(&id, server.now);
    server.run();
    assert!(!app.read(|state| state.is_busy("mia")));
}

#[test]
fn a_session_that_does_not_start_fails_its_request_and_retry_runs_it_again() {
    let mut server = Server::new(team());
    let app = server.open();
    server.refuses_turns = true;
    app.say("shop", "mia", "Fix the login", server.now);
    server.run();
    let failed = app.read(|state| state.group_requests[0].clone());
    assert_eq!(failed.status, "failed");
    assert!(app.read(|state| state.agent("mia").unwrap().thread_id.is_none()));
    server.refuses_turns = false;
    app.retry(&failed.id, server.now);
    server.run();
    assert_eq!(server.turns.len(), 1);
    assert!(server.turns[0].text.contains("Fix the login"));
}

/// The team decides alone, and Mia has handed #12 to Leo.
fn handed_out() -> (Server, Runtime) {
    let mut doc = team();
    doc["groups"][0]["decidePolicy"] = json!("decide");
    let mut server = Server::new(doc);
    let app = server.open();
    app.say("shop", "mia", "Fix the issues", server.now);
    server.run();
    server.end("mia", "completed", "", &["@Leo: #12 Fix the login"]);
    (server, app)
}

fn refuse_as_busy(server: &mut Server, agent: &str) {
    let thread = server.turn_of(0, agent).thread_id;
    let view = server.threads.get_mut(&thread).unwrap();
    let run = view.runs.last().unwrap().id.clone();
    view.turn_items.push(Item {
        run_id: Some(run),
        kind: "error".into(),
        status: "failed".into(),
        failure: json!({ "class": "usage_limit", "message": "Too many requests." }),
        ..Item::default()
    });
    server.end(agent, "failed", "", &[]);
}

fn latest_status(app: &Runtime, agent: &str) -> String {
    app.read(|state| state.latest_request(agent).unwrap().status.clone())
}

#[test]
fn a_team_that_decides_alone_sits_a_busy_provider_out_before_it_hands_the_work_on() {
    let (mut server, app) = handed_out();
    for _ in 0..8 {
        refuse_as_busy(&mut server, "leo");
        assert_eq!(latest_status(&app, "leo"), "running");
        assert!(!app.read(|state| state.is_busy("mia")));
        let turns = server.turns.len();
        while server.turns.len() == turns {
            server.wait(5_000);
        }
        let thread = server.turn_of(0, "leo").thread_id;
        server.show(&thread);
    }
    refuse_as_busy(&mut server, "leo");
    assert_eq!(latest_status(&app, "leo"), "failed");
    assert!(app.read(|state| state.is_busy("mia")));
    // The same work goes to Ana on the same card, no deeper than before.
    server.end("mia", "completed", "", &["@Ana: #12 Fix the login"]);
    let (leo, ana) = app.read(|state| {
        let task = |agent: &str| {
            let mut tasks = state.tasks.iter();
            let task = tasks.rfind(|task| task.agent_id == agent && task.assigned_by.is_some());
            task.cloned().unwrap()
        };
        (task("leo"), task("ana"))
    });
    assert!(leo.card.is_some());
    assert_eq!((ana.card, ana.depth), (leo.card, leo.depth));
}

#[test]
fn stop_ends_a_member_that_only_waits_for_its_provider_and_retry_starts_it_again() {
    let (mut server, app) = handed_out();
    refuse_as_busy(&mut server, "leo");
    let turns = server.turns.len();
    let id = app.read(|state| state.latest_request("leo").unwrap().id.clone());
    app.stop(&id, server.now);
    server.run();
    assert_eq!(latest_status(&app, "leo"), "stopped");
    server.wait(1_200_000);
    assert_eq!(server.turns.len(), turns);
    app.retry(&id, server.now);
    server.run();
    assert_eq!(latest_status(&app, "leo"), "running");
    assert!(server.turn_of(0, "leo").text.contains("Fix the login"));
}

/// Leo is stopped while it waits for its provider.
fn stopped_while_waiting() -> (Server, Runtime, Task) {
    let (mut server, app) = handed_out();
    refuse_as_busy(&mut server, "leo");
    let request = app.read(|state| state.latest_request("leo").unwrap().clone());
    app.stop(&request.id, server.now);
    server.run();
    let task = app.read(|state| state.handoff_of(&request).unwrap().clone());
    assert_eq!((task.status.as_str(), task.returned), ("stopped", false));
    (server, app, task)
}

fn on_card(app: &Runtime, card: Option<u64>) -> Vec<Task> {
    app.read(|state| {
        let tasks = state.tasks.iter();
        tasks
            .filter(|task| task.card == card && task.assigned_by.is_some())
            .cloned()
            .collect()
    })
}

#[test]
fn a_stopped_card_goes_back_to_to_do_once_its_member_has_another_card() {
    let (mut server, app, stopped) = stopped_while_waiting();
    app.say("shop", "mia", "Give Leo the docs", server.now);
    server.run();
    server.end("mia", "completed", "", &["@Leo: #13 Write the docs"]);
    server.run();
    assert!(server.turn_of(0, "leo").text.contains("Write the docs"));
    let tasks = on_card(&app, stopped.card);
    let waiting: Vec<&Task> = tasks.iter().filter(|task| task.waits_in_queue()).collect();
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].supersedes.as_ref(), Some(&stopped.id));
    assert!(
        tasks
            .iter()
            .any(|task| task.id == stopped.id && task.returned)
    );
}

#[test]
fn retry_goes_on_with_a_stopped_card_and_makes_no_second_one() {
    let (mut server, app, stopped) = stopped_while_waiting();
    let id = app.read(|state| state.latest_request("leo").unwrap().id.clone());
    app.retry(&id, server.now);
    server.run();
    let tasks = on_card(&app, stopped.card);
    assert_eq!(tasks.len(), 1);
    assert_eq!(
        (tasks[0].id.as_str(), tasks[0].status.as_str()),
        (stopped.id.as_str(), "running")
    );
}

#[test]
fn a_retry_the_server_cannot_take_says_so_and_can_be_pressed_again() {
    let mut server = Server::new(team());
    let app = server.open();
    server.refuses_turns = true;
    app.say("shop", "mia", "Fix the login", server.now);
    server.run();
    server.refuses_turns = false;
    let id = app.read(|state| state.group_requests[0].id.clone());
    server.offline = true;
    app.retry(&id, server.now);
    server.run();
    assert!(server.turns.is_empty());
    let note = "@Mia was not started again: The connection closed. Press Retry once that is fixed.";
    assert!(app.read(|state| told(state).iter().any(|line| line == note)));
    server.offline = false;
    app.retry(&id, server.now);
    server.run();
    assert_eq!(server.turns.len(), 1);
}

#[test]
fn the_user_sends_a_planned_task_to_its_member_once() {
    let mut server = Server::new(team());
    let app = server.open();
    // As an approved plan leaves it: for Leo, outside the queue.
    app.edit(server.now, |state| {
        state.tasks.push(Task {
            id: "plan-1".into(),
            agent_id: "leo".into(),
            title: "Draw the login form".into(),
            status: "queued".into(),
            progress: json!(0),
            started_at: iso(START),
            assigned_by: Some("mia".into()),
            depth: Some(0),
            ..Task::default()
        });
    });
    server.run();
    app.send_task("plan-1", server.now);
    app.send_task("plan-1", server.now);
    server.run();
    app.send_task("plan-1", server.now);
    server.run();
    assert_eq!(server.turns.len(), 1);
    assert!(
        server
            .turn_of(0, "leo")
            .text
            .contains("Draw the login form")
    );
    server.end("leo", "completed", "Drawn.", &[]);
    let status = app.read(|state| state.task("plan-1").unwrap().status.clone());
    assert_eq!(status, "completed");
}

#[test]
fn a_member_works_in_a_worktree_of_its_own_in_a_git_project() {
    let mut server = Server::new(team());
    server.is_git = true;
    let app = server.open();
    app.set_facts(Facts::default());
    app.say("shop", "mia", "Fix the login", server.now);
    server.run();
    server.end("mia", "completed", "", &["@Leo: Fix the login form"]);
    let place = |turn: &StartTurn| turn.creates.as_ref().unwrap().place.clone();
    assert_eq!(place(&server.turn_of(0, "mia")), Place::ProjectFolder);
    assert_eq!(place(&server.turn_of(0, "leo")), Place::NewWorktree);
}

#[test]
fn what_could_not_be_saved_is_saved_once_the_server_is_back() {
    let mut server = Server::new(team());
    let app = server.open();
    server.offline = true;
    app.edit(server.now, |state| state.groups[0].name = "Store".into());
    server.wait(10_000);
    assert_eq!(
        server.notices,
        [Notice::SaveFailed("The connection closed.".into())]
    );
    server.offline = false;
    server.wait(30_000);
    assert_eq!(server.saved().groups[0].name, "Store");
    assert!(!app.has_unsaved());
}

#[test]
fn a_deleted_team_is_cleared_with_its_sessions_when_its_hour_is_over() {
    let mut state = team();
    state["groups"][0]["deletedAt"] = json!(iso(START));
    state["groups"][0]["deleteSessions"] = json!(true);
    state["agents"][1]["threadId"] = json!("leo-thread");
    state["agents"][1]["sessionTagged"] = json!(true);
    let mut server = Server::new(state);
    server.open();
    server.wait(59 * 60_000);
    assert_eq!(server.saved().groups.len(), 1);
    server.wait(2 * 60_000);
    assert!(server.saved().groups.is_empty() && server.saved().agents.is_empty());
    let deleted = Call::DeleteThread {
        thread_id: "leo-thread".into(),
        with_history: false,
    };
    assert!(server.calls.contains(&deleted));
}

#[test]
fn an_app_with_an_old_copy_keeps_a_team_brought_back_elsewhere() {
    let mut state = team();
    state["groups"][0]["deletedAt"] = json!(iso(START));
    state["groups"][0]["deleteSessions"] = json!(true);
    state["agents"][1]["threadId"] = json!("leo-thread");
    state["agents"][1]["sessionTagged"] = json!(true);
    let mut server = Server::new(state);
    server.open();
    // This app sleeps, and hears nothing of it.
    let group = server.state["groups"][0].as_object_mut().unwrap();
    group.shift_remove("deletedAt");
    server.revision += 1;
    server.wait(61 * 60_000);
    server.wait(6_000);
    assert_eq!(server.saved().groups.len(), 1);
    assert!(server.saved().agent("leo").is_some());
    let deletes = |call: &&Call| matches!(call, Call::DeleteThread { .. });
    assert_eq!(server.calls.iter().filter(deletes).count(), 0);
}

#[test]
fn a_deleted_team_waits_until_the_server_can_be_asked() {
    let mut state = team();
    state["groups"][0]["deletedAt"] = json!(iso(START));
    let mut server = Server::new(state);
    server.open();
    server.offline = true;
    server.wait(61 * 60_000);
    assert_eq!(server.saved().groups.len(), 1);
    server.offline = false;
    server.wait(11 * 60_000);
    server.wait(6_000);
    assert!(server.saved().groups.is_empty());
}

/// Leo is deleted since `START`, with a session and a chat of its profile.
fn without_leo() -> Value {
    let mut state = team();
    let mut leo = state["agents"].as_array_mut().unwrap().remove(1);
    leo["profileId"] = json!("coder");
    state["tombstones"] = json!({ "agents": ["leo"] });
    state["deletedAgents"] = json!([{
        "id": "leo", "deletedAt": iso(START), "agent": leo,
        "threadIds": ["leo-thread"], "profileThreadIds": ["profile-thread"],
    }]);
    state
}

fn deletes(server: &Server, thread_id: &str) -> usize {
    let call = Call::DeleteThread {
        thread_id: thread_id.into(),
        with_history: true,
    };
    server.calls.iter().filter(|made| **made == call).count()
}

#[test]
fn a_deleted_agent_keeps_its_chats_for_an_hour() {
    let mut server = Server::new(without_leo());
    server.open();
    server.wait(59 * 60_000);
    assert_eq!(server.saved().deleted_agents.len(), 1);
    assert_eq!(deletes(&server, "leo-thread"), 0);
    server.wait(2 * 60_000);
    server.wait(6_000);
    assert!(server.saved().deleted_agents.is_empty());
    assert_eq!(deletes(&server, "leo-thread"), 1);
    assert_eq!(deletes(&server, "profile-thread"), 1);
}

#[test]
fn chats_of_an_agent_deleted_while_the_app_was_closed_go_at_the_next_start() {
    let mut state = without_leo();
    state["agents"][0]["profileId"] = json!("coder");
    let mut server = Server::new(state);
    server.now += 3 * 60 * 60_000;
    server.open();
    server.wait(6_000);
    assert!(server.saved().deleted_agents.is_empty());
    assert_eq!(deletes(&server, "leo-thread"), 1);
    // Another agent uses that profile.
    assert_eq!(deletes(&server, "profile-thread"), 0);
}

#[test]
fn chats_that_could_not_be_deleted_are_tried_again() {
    let mut server = Server::new(without_leo());
    server.open();
    server.offline = true;
    server.wait(61 * 60_000);
    assert_eq!(server.saved().deleted_agents.len(), 1);
    // Without the server's copy nobody knows whether it was brought back.
    assert_eq!(deletes(&server, "leo-thread"), 0);
    server.offline = false;
    server.wait(11 * 60_000);
    server.wait(6_000);
    assert!(server.saved().deleted_agents.is_empty());
}

#[test]
fn an_app_with_an_old_copy_keeps_the_chats_of_an_agent_brought_back_elsewhere() {
    let mut server = Server::new(without_leo());
    let (one, _two) = (server.open(), server.open());
    one.edit(server.now, |state| {
        let mut entry = state.deleted_agents.remove(0);
        entry.agent.id = "leo2".into();
        entry.agent.thread_id = Some("leo-thread".into());
        state.agents.push(entry.agent);
    });
    server.wait(6_000);
    server.wait(61 * 60_000);
    assert_eq!(deletes(&server, "leo-thread"), 0);
    assert_eq!(deletes(&server, "profile-thread"), 0);
    assert!(server.saved().agent("leo2").is_some());
}

#[test]
fn bringing_an_agent_back_while_its_chats_are_deleted_keeps_the_rest() {
    let mut server = Server::new(without_leo());
    server.open();
    server.restores_on_delete = true;
    server.wait(61 * 60_000);
    assert_eq!(deletes(&server, "leo-thread"), 1);
    assert_eq!(deletes(&server, "profile-thread"), 0);
}

#[test]
fn a_chat_that_a_live_agent_holds_is_never_deleted() {
    let mut state = without_leo();
    state["agents"][0]["threadId"] = json!("leo-thread");
    let mut server = Server::new(state);
    server.open();
    server.wait(61 * 60_000);
    assert_eq!(deletes(&server, "leo-thread"), 0);
    assert_eq!(deletes(&server, "profile-thread"), 1);
}

#[test]
fn profile_chats_stay_while_another_deleted_agent_can_still_come_back() {
    let mut state = without_leo();
    let mut second = state["deletedAgents"][0].clone();
    second["id"] = json!("eve");
    second["agent"]["id"] = json!("eve");
    second["deletedAt"] = json!(iso(START + 30 * 60_000));
    second["threadIds"] = json!([]);
    state["deletedAgents"].as_array_mut().unwrap().push(second);
    let mut server = Server::new(state);
    server.open();
    server.wait(61 * 60_000);
    assert_eq!(deletes(&server, "leo-thread"), 1);
    assert_eq!(deletes(&server, "profile-thread"), 0);
    // Its hour is over too.
    server.wait(30 * 60_000);
    assert_eq!(deletes(&server, "profile-thread"), 1);
}

#[test]
fn an_unreadable_time_of_deletion_deletes_nothing() {
    let mut state = without_leo();
    state["deletedAgents"][0]["deletedAt"] = json!("yesterday");
    let mut server = Server::new(state);
    server.open();
    server.wait(30 * 24 * 60 * 60_000);
    assert_eq!(deletes(&server, "leo-thread"), 0);
    assert_eq!(server.saved().deleted_agents.len(), 1);
}

#[test]
fn a_team_moved_to_another_project_leaves_nothing_behind() {
    let mut server = Server::new(team());
    let app = server.open();
    app.say("shop", "mia", "Fix the login", server.now);
    server.run();
    server.end("mia", "completed", "All good.", &[]);
    server.wait(6_000);
    let mut moved = server.state.clone();
    for list in ["agents", "groups", "tasks", "groupRequests"] {
        moved[list] = json!([]);
    }
    server.keep(&moved.to_string());
    app.refresh(server.now);
    server.wait(6_000);
    let saved = server.saved();
    assert!(saved.groups.is_empty() && saved.agents.is_empty());
    assert!(saved.group_requests.is_empty() && saved.tasks.is_empty());
}

/// A `team_queue_add` call of the manager, as the server carries it out: the card is saved at once.
fn add_on_server(server: &mut Server, id: &str, card: u64) {
    let turn = server.turn_of(0, "mia");
    let task = json!({
        "id": id, "agentId": "mia", "title": format!("Work {id}"), "status": "queued",
        "progress": 0, "startedAt": iso(server.now), "assignedBy": "mia", "card": card,
        "queue": { "groupId": "shop", "key": id, "manual": true },
    });
    server.state["tasks"].as_array_mut().unwrap().push(task);
    server.state["groups"][0]["cardCount"] = json!(card);
    server.revision += 1;
    let view = server.threads.get_mut(&turn.thread_id).unwrap();
    view.turn_items.push(Item {
        run_id: view.runs.last().map(|run| run.id.clone()),
        kind: "dynamic_tool".into(),
        status: "completed".into(),
        tool_name: "team_queue_add".into(),
        input: json!({ "tasks": [{ "key": id, "task": format!("Work {id}") }] }),
        output: json!({ "message": format!("Card #{card}. {BOARD_UPDATED}") }),
        ..Item::default()
    });
}

#[test]
fn a_card_shows_while_the_manager_works_and_is_made_only_once() {
    for status in ["completed", "interrupted"] {
        let mut server = Server::new(team());
        let app = server.open();
        app.say("shop", "mia", "Plan the work", server.now);
        server.run();
        add_on_server(&mut server, "a", 1);
        let thread = server.turn_of(0, "mia").thread_id;
        server.show(&thread);
        let waiting = |state: &State| {
            let cards = state.tasks.iter().filter(|task| task.waits_in_queue());
            cards.filter_map(|task| task.card).collect::<Vec<_>>()
        };
        assert_eq!(app.read(waiting), [1]);

        add_on_server(&mut server, "b", 2);
        server.end("mia", status, "Planned.", &[]);
        server.wait(60_000);
        assert_eq!(app.read(waiting), [1, 2], "{status}");
        assert_eq!(waiting(&server.saved()), [1, 2], "{status}");
        let chat = told(&server.saved());
        assert!(
            !chat.iter().any(|text| text.contains("already")),
            "{chat:?}"
        );
    }
}

#[test]
fn a_card_made_on_the_server_goes_out_in_the_same_turn() {
    let mut server = Server::new(team());
    let app = server.open();
    app.say("shop", "mia", "Fix it", server.now);
    server.run();
    add_on_server(&mut server, "a", 1);
    let turn = server.turn_of(0, "mia");
    let view = server.threads.get_mut(&turn.thread_id).unwrap();
    view.turn_items.push(Item {
        run_id: view.runs.last().map(|run| run.id.clone()),
        kind: "dynamic_tool".into(),
        status: "completed".into(),
        tool_name: "team_send".into(),
        input: json!({ "message": "Go", "tasks": [{ "card": 1, "to": "Leo" }] }),
        ..Item::default()
    });
    server.end("mia", "completed", "Leo is on it.", &[]);
    assert!(server.turn_of(0, "leo").text.contains("Work a"));
    let state = server.saved();
    assert_eq!(
        state
            .tasks
            .iter()
            .filter(|task| task.card == Some(1))
            .count(),
        1
    );
}

#[test]
fn refreshes_that_wait_for_the_same_read_are_one() {
    let mut server = Server::new(team());
    let app = server.open();
    server.calls.clear();
    for _ in 0..20 {
        app.refresh(server.now);
    }
    server.run();
    let reads = server.calls.iter().filter(|call| **call == Call::Load);
    assert_eq!(reads.count(), 2);
}

/// Mia gives Leo work, and Leo hands it on to Ana.
fn workflow() -> Value {
    let mut state = team();
    let link = |source: &str, target: &str, label: Value| {
        json!({
            "id": format!("{source}-{target}"), "source": source, "target": target,
            "kind": "delegation", "condition": "always", "label": label,
        })
    };
    state["edges"] = json!([
        link("mia", "leo", Value::Null),
        link("leo", "ana", json!("code changed")),
    ]);
    state
}

/// Mia manages Leo and Ana, who hand work back and forth; Ana to Leo may happen twice.
fn looped_workflow() -> Value {
    let mut state = team();
    let link = |source: &str, target: &str, max: Value| {
        let mut link = json!({
            "id": format!("{source}-{target}"), "source": source, "target": target,
            "kind": "delegation", "condition": "always", "label": Value::Null,
        });
        if !max.is_null() {
            link["maxLoops"] = max;
        }
        link
    };
    state["groups"][0]["handoffLimit"] = json!(20);
    state["edges"] = json!([
        link("mia", "leo", Value::Null),
        link("leo", "ana", Value::Null),
        link("ana", "leo", json!(2)),
    ]);
    state
}

#[test]
fn a_loop_past_its_max_loops_is_refused_and_wakes_the_manager() {
    let mut server = Server::new(looped_workflow());
    let app = server.open();
    app.say("shop", "mia", "Fix the login", server.now);
    server.run();
    server.end("mia", "completed", "Leo starts.", &["@Leo: Start the loop"]);
    let leo_thread = server.turn_of(0, "leo").thread_id;
    server.end("leo", "completed", "To Ana 1.", &["@Ana: Round 1"]);
    server.end("ana", "completed", "To Leo 1.", &["@Leo: Round 2"]);
    server.end("leo", "completed", "To Ana 2.", &["@Ana: Round 3"]);
    server.end("ana", "completed", "To Leo 2.", &["@Leo: Round 4"]);
    server.end("leo", "completed", "To Ana 3.", &["@Ana: Round 5"]);
    let leo_turns = server
        .turns
        .iter()
        .filter(|turn| turn.thread_id == leo_thread)
        .count();
    let before = server.turns.len();
    server.end("ana", "completed", "One more.", &["@Leo: Round 6"]);

    let leo_after = server
        .turns
        .iter()
        .filter(|turn| turn.thread_id == leo_thread)
        .count();
    assert_eq!(
        leo_after, leo_turns,
        "the third Ana-to-Leo hand-off is not started"
    );
    assert_eq!(server.turns.len(), before + 1, "only the manager is woken");
    let manager_turn = &server.turns[before];
    assert!(manager_turn.text.contains("limit of 2 hand-offs"));
    let chat = told(&server.saved());
    assert!(
        chat.iter().any(|text| {
            text.contains("Not handed out to @Leo")
                && text.contains("limit of 2 hand-offs")
                && text.contains("@Mia was woken to decide")
        }),
        "{chat:?}"
    );
    let saved = server.saved();
    let trips = saved
        .tasks
        .iter()
        .filter(|task| task.assigned_by.as_deref() == Some("ana") && task.agent_id == "leo")
        .count();
    assert_eq!(trips, 2);
}

/// Leo did what Mia gave it and handed the next work to Ana.
fn passed_on() -> Server {
    let mut server = Server::new(workflow());
    let app = server.open();
    app.say("shop", "mia", "Fix the login", server.now);
    server.run();
    server.end("mia", "completed", "Leo is on it.", &["@Leo: Fix it"]);
    let leo = server.turn_of(0, "leo").text;
    assert!(
        leo.contains("@Ana (Developer): when \"code changed\""),
        "{leo}"
    );
    // Nothing beside that choice tells a member to answer whoever asked.
    assert!(!leo.contains("reply to them with the result only"), "{leo}");
    server.end("leo", "completed", "Ana checks it.", &["@Ana: Check it"]);
    server
}

#[test]
fn a_member_hands_its_work_on_and_the_manager_is_not_woken_for_it() {
    let server = passed_on();
    assert_eq!(server.turns.len(), 3);
    let ana = server.turn_of(0, "ana").text;
    assert!(
        ana.contains("There is no one you can hand work to"),
        "{ana}"
    );
    assert!(ana.contains("report to @Mia with team_send"), "{ana}");
}

#[test]
fn the_last_member_may_report_to_the_manager_and_nobody_else_is_woken() {
    let mut server = passed_on();
    server.end("ana", "completed", "Told Mia.", &["@Mia it all works"]);
    assert_eq!(server.turns.len(), 4);
    assert!(server.turn_of(0, "mia").text.contains("it all works"));
    let saved = server.saved();
    assert!(saved.tasks.iter().all(|task| task.status == "completed"));
    assert!(saved.agent("leo").unwrap().pending_replies.is_empty());
}

#[test]
fn a_line_for_the_manager_is_a_report_and_no_work() {
    let mut server = passed_on();
    server.end("ana", "completed", "Told Mia.", &["@Mia: it all works"]);
    assert!(server.turn_of(0, "mia").text.contains("it all works"));
    let saved = server.saved();
    assert!(
        saved
            .tasks
            .iter()
            .all(|task| task.agent_id != "mia" || task.assigned_by.is_none())
    );
    assert!(
        told(&saved)
            .iter()
            .any(|text| text.contains("it all works"))
    );
}

#[test]
fn the_last_member_may_answer_whoever_gave_it_the_work() {
    let mut server = passed_on();
    server.end("ana", "completed", "It all works.", &[]);
    assert_eq!(server.turns.len(), 4);
    assert!(server.turn_of(0, "leo").text.contains("It all works."));
}

/// Mia asked the user which database to use; the id of that message.
fn asked() -> (Server, Runtime, String) {
    let mut server = Server::new(workflow());
    let app = server.open();
    app.say("shop", "mia", "Build the shop", server.now);
    server.run();
    let mia = server.turn_of(0, "mia");
    assert!(mia.text.contains("call team_send with `ask`"));
    let view = server.threads.get_mut(&mia.thread_id).unwrap();
    view.turn_items.push(Item {
        run_id: view.runs.last().map(|run| run.id.clone()),
        kind: "dynamic_tool".into(),
        status: "completed".into(),
        tool_name: "team_send".into(),
        input: json!({
            "message": "I recommend Postgres.",
            "ask": { "question": "Which database?", "options": ["Postgres", "SQLite"] },
        }),
        ..Item::default()
    });
    server.end("mia", "completed", "", &[]);
    let saved = server.saved();
    let question = saved.log("shop").iter().find(|it| it.ask.is_some());
    let question = question.unwrap();
    assert!(question.for_user);
    assert_eq!(question.ask.as_ref().unwrap().options.len(), 2);
    let id = question.id.clone();
    (server, app, id)
}

#[test]
fn an_answer_reaches_the_manager_with_its_question() {
    let (mut server, app, question) = asked();
    assert_eq!(server.turns.len(), 1);
    app.answer_question("shop", &question, Some("SQLite"), server.now);
    server.run();
    assert_eq!(server.turns.len(), 2);
    let turn = server.turn_of(0, "mia").text;
    assert!(
        turn.contains("[The user answers your question \"Which database?\"]\nSQLite"),
        "{turn}"
    );
    assert!(!turn.contains("has not answered yet"), "{turn}");
    // It is answered once.
    app.answer_question("shop", &question, Some("Postgres"), server.now);
    server.run();
    assert_eq!(server.turns.len(), 2);
}

#[test]
fn a_question_stays_open_after_a_restart_and_can_be_dismissed() {
    let (mut server, _, question) = asked();
    server.close_all();
    let app = server.open();
    server.run();
    let still_open = |app: &Runtime| {
        app.read(|state| {
            let mut log = state.log("shop").iter();
            log.any(|message| message.open_question().is_some())
        })
    };
    assert!(still_open(&app));
    app.say("shop", "mia", "How is it going?", server.now);
    server.run();
    let listed = |server: &Server| {
        let turns = server.turns.iter();
        turns
            .filter(|it| it.text.contains("has not answered yet"))
            .count()
    };
    assert_eq!(listed(&server), 1);
    app.answer_question("shop", &question, None, server.now);
    server.run();
    assert!(!still_open(&app));
    let last = server.turns.last().unwrap();
    assert!(
        last.text
            .contains("dismissed your question \"Which database?\""),
        "{}",
        last.text
    );
}

#[test]
fn a_member_hears_when_the_one_it_wanted_to_hand_work_to_is_free() {
    let mut server = Server::new(workflow());
    let app = server.open();
    app.say("shop", "mia", "Fix the login", server.now);
    server.run();
    server.end(
        "mia",
        "completed",
        "Both are on it.",
        &["@Leo: Fix it\n@Ana: Write the notes"],
    );
    let leo = server.turn_of(0, "leo");
    let view = server.threads.get_mut(&leo.thread_id).unwrap();
    view.turn_items.push(Item {
        run_id: view.runs.last().map(|run| run.id.clone()),
        kind: "dynamic_tool".into(),
        status: "failed".into(),
        tool_name: "team_send".into(),
        input: json!({ "message": "@Ana: Check it" }),
        ..Item::default()
    });
    server.end("leo", "completed", "Fixed; Ana is busy.", &[]);
    assert_eq!(server.saved().agent("leo").unwrap().waits_for.len(), 1);
    server.end("ana", "completed", "Written.", &[]);
    let leo = server.turn_of(0, "leo").text;
    assert!(leo.contains("is free now"), "{leo}");
    assert!(server.saved().agent("leo").unwrap().waits_for.is_empty());
}

/// Ends the newest runs of these agents before the app hears of any of them.
fn end_together(server: &mut Server, ends: &[(&str, &str)]) {
    let mut threads = Vec::new();
    for (agent, text) in ends {
        let thread = server.turn_of(0, agent).thread_id;
        let view = server.threads.get_mut(&thread).unwrap();
        let run = view.runs.last_mut().unwrap();
        run.status = "completed".into();
        let run_id = Some(run.id.clone());
        view.messages.push(Said {
            run_id,
            role: "assistant".into(),
            text: (*text).into(),
            streaming: false,
        });
        threads.push(thread);
    }
    server.now += 1_000;
    for thread_id in threads {
        for client in &server.clients {
            let session = Session {
                view: server.threads[&thread_id].clone(),
                ..Session::default()
            };
            client.session(&thread_id, session, server.now);
        }
    }
    server.run();
}

#[test]
fn two_members_that_finish_at_once_wake_whoever_asked_once() {
    let mut server = Server::new(team());
    let app = server.open();
    app.say("shop", "mia", "Fix the login", server.now);
    server.run();
    server.end(
        "mia",
        "completed",
        "Both are on it.",
        &["@Leo: Fix it\n@Ana: Write the notes"],
    );
    end_together(&mut server, &[("leo", "Fixed."), ("ana", "Written.")]);
    assert_eq!(server.turns.len(), 4);
    let mia = server.turn_of(0, "mia").text;
    assert!(mia.contains("Fixed.") && mia.contains("Written."), "{mia}");
    assert!(mia.contains("[Everyone you asked has replied]"), "{mia}");
}

#[test]
fn a_member_hears_of_one_that_got_free_while_its_own_turn_still_ran() {
    let mut server = Server::new(workflow());
    let app = server.open();
    app.say("shop", "mia", "Fix the login", server.now);
    server.run();
    server.end(
        "mia",
        "completed",
        "Both are on it.",
        &["@Leo: Fix it\n@Ana: Write the notes"],
    );
    // Leo is refused while Ana works, and Ana ends before Leo's turn does.
    let leo = server.turn_of(0, "leo");
    let view = server.threads.get_mut(&leo.thread_id).unwrap();
    view.turn_items.push(Item {
        run_id: view.runs.last().map(|run| run.id.clone()),
        kind: "dynamic_tool".into(),
        status: "failed".into(),
        tool_name: "team_send".into(),
        input: json!({ "message": "@Ana: Check it" }),
        ..Item::default()
    });
    server.end("ana", "completed", "Written.", &[]);
    server.end("leo", "completed", "Fixed; Ana is busy.", &[]);
    let leo = server.turn_of(0, "leo").text;
    assert!(leo.contains("is free now"), "{leo}");
    assert!(server.saved().agent("leo").unwrap().waits_for.is_empty());
}

/// A `team_send` call of the newest run of an agent, which has not ended.
fn call_team_send(server: &mut Server, agent: &str, status: &str, input: Value) {
    let thread = server.turn_of(0, agent).thread_id;
    let view = server.threads.get_mut(&thread).unwrap();
    view.turn_items.push(Item {
        run_id: view.runs.last().map(|run| run.id.clone()),
        kind: "dynamic_tool".into(),
        status: status.into(),
        tool_name: "team_send".into(),
        input,
        ..Item::default()
    });
}

#[test]
fn what_the_manager_tells_the_user_survives_a_run_that_fails_and_goes_on() {
    let mut server = Server::new(workflow());
    let app = server.open();
    app.say("shop", "mia", "Build the shop", server.now);
    server.run();
    let ask =
        json!({ "message": "I recommend Postgres.", "ask": { "question": "Which database?" } });
    let news = json!({ "message": "@user the deploy window closed." });
    call_team_send(&mut server, "mia", "completed", ask.clone());
    call_team_send(&mut server, "mia", "completed", news.clone());
    server.end("mia", "failed", "", &[]);
    assert_eq!(server.turns.len(), 2, "the run is continued");
    server.wait(5_000);
    let for_user = |server: &Server| {
        let saved = server.saved();
        let log = saved.log("shop").iter();
        log.filter(|message| message.for_user)
            .map(|message| message.text.clone())
            .collect::<Vec<_>>()
    };
    let both = ["I recommend Postgres.", "@user the deploy window closed."];
    assert_eq!(for_user(&server), both);
    // The continued run says both again.
    call_team_send(&mut server, "mia", "completed", ask);
    call_team_send(&mut server, "mia", "completed", news);
    server.end("mia", "completed", "", &[]);
    server.wait(5_000);
    assert_eq!(for_user(&server), both);
    let notices = server.notices.iter();
    let told = notices.filter(|notice| matches!(notice, Notice::ForUser { .. }));
    assert_eq!(told.count(), 2);
}

/// Mia gave Leo and Ana work, and Leo was refused as he wanted to hand Ana more.
fn waiting_for_ana() -> (Server, Runtime) {
    let mut server = Server::new(workflow());
    let app = server.open();
    app.say("shop", "mia", "Fix the login", server.now);
    server.run();
    server.end(
        "mia",
        "completed",
        "Both are on it.",
        &["@Leo: Fix it\n@Ana: Write the notes"],
    );
    call_team_send(
        &mut server,
        "leo",
        "failed",
        json!({ "message": "@Ana: Check it" }),
    );
    server.end("leo", "completed", "Fixed; Ana is busy.", &[]);
    assert_eq!(server.saved().agent("leo").unwrap().waits_for.len(), 1);
    (server, app)
}

fn heard_ana_is_free(server: &Server) {
    let leo = server.turn_of(0, "leo").text;
    assert!(leo.contains("is free now"), "{leo}");
    assert!(server.saved().agent("leo").unwrap().waits_for.is_empty());
}

#[test]
fn a_member_hears_that_one_whose_run_was_lost_is_free() {
    let (mut server, _app) = waiting_for_ana();
    let ana = server.turn_of(0, "ana").thread_id;
    let run = &mut server.threads.get_mut(&ana).unwrap().runs[0];
    run.user_message_id = "gone".into();
    run.status = "completed".into();
    server.wait(10 * LEASE_MS);
    server.show(&ana);
    heard_ana_is_free(&server);
}

#[test]
fn a_member_hears_that_one_whose_task_the_user_marked_done_is_free() {
    let (mut server, app) = waiting_for_ana();
    let task = app.read(|state| {
        let mut tasks = state.tasks.iter();
        tasks
            .find(|task| task.agent_id == "ana")
            .unwrap()
            .id
            .clone()
    });
    app.complete_task(&task, server.now);
    server.run();
    heard_ana_is_free(&server);
}
