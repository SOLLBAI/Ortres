//! Runs the agent teams of every project while the app is open, also when no page shows them.
//!
//! The rules are `ortres_shared::team_runtime`; the server has no part that starts members by
//! itself, so each open client does it, and leases on the server keep two of them from doing the
//! same work. This carries out what the rules ask for and tells them what the sessions say.

mod calls;
mod cleanup;
mod session;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use gpui_kit::*;
use ortres_client::connection::{ConnectionStatus, RpcError, Session};
use ortres_client::store::{OpenThread, Row, ThreadState};
use ortres_shared::team_runtime::deletion::PurgedMember;
use ortres_shared::team_runtime::runtime::{CallError, Effect, Facts, Notice, Runtime};
use ortres_shared::team_runtime::state::State;
use ortres_shared::team_runtime::workflow::Harness;
use serde_json::{Value, json};

use self::calls::Caller;
use crate::data::DataError;
use crate::live::commands::{holds, new_id, now_ms, reason};
use crate::live::{self, Live};
use crate::screens::agents::workspace::document::{self, flag, list, text, texts};
use crate::screens::agents::workspace::{form, providers};

const REFRESH: Duration = Duration::from_secs(60);
const REFRESH_MS: i64 = 60_000;
const MAX_REPEATS: u32 = 2;
const OPERATE: &str = "orchestration:operate";
const READ: &str = "orchestration:read";

/// What a page that shows a project's teams hears.
#[derive(Clone, Debug, PartialEq)]
pub enum TeamEvent {
    Changed {
        project_id: String,
    },
    Told {
        project_id: String,
        notice: Notice,
    },
    /// The worktree of a member whose team is gone could not be removed.
    WorktreeKept {
        project_id: String,
        agent_name: String,
    },
    /// The document could not be read; without an error, this version does not understand it.
    Unread {
        project_id: String,
        error: Option<DataError>,
    },
}

impl TeamEvent {
    pub fn project_id(&self) -> &str {
        match self {
            Self::Changed { project_id }
            | Self::Told { project_id, .. }
            | Self::WorktreeKept { project_id, .. }
            | Self::Unread { project_id, .. } => project_id,
        }
    }
}

struct Followed {
    thread: OpenThread,
    seen: Option<Arc<ThreadState>>,
}

struct Project {
    runtime: Runtime,
    root: String,
    threads: HashMap<String, Followed>,
    version: u64,
    was_ready: bool,
    read_at: i64,
    /// The conversations that have older messages on the server.
    older: Vec<String>,
    /// Members of teams that are gone, until their worktree is looked for.
    cleared: Vec<PurgedMember>,
    /// Left sessions with a command under way, or with one that failed.
    handled: HashSet<String>,
}

/// A command whose answer got lost with the connection.
struct Repeat {
    project_id: String,
    id: u64,
    method: &'static str,
    payload: Value,
    repeats: u32,
    /// The session that got lost with the answer.
    session: Option<Arc<Session>>,
}

pub struct Teams {
    projects: BTreeMap<String, Project>,
    /// Projects whose document was looked at, so that one without a team costs nothing more.
    looked: HashSet<String>,
    /// Those that could not be read; looked at again with the next refresh.
    unread: Vec<String>,
    repeats: Vec<Repeat>,
    client_id: String,
    config: Option<Arc<Value>>,
    rows: Option<Arc<Vec<Row>>>,
    connected: bool,
    clock: Option<(i64, Task<()>)>,
    _live: Subscription,
    _refresh: Task<()>,
}

impl EventEmitter<TeamEvent> for Teams {}

struct Running(Entity<Teams>);

impl Global for Running {}

impl Teams {
    /// The one runner of this app. It lives as long as the app.
    pub fn shared(cx: &mut App) -> Entity<Self> {
        if let Some(running) = cx.try_global::<Running>() {
            return running.0.clone();
        }
        let teams = cx.new(Self::new);
        cx.set_global(Running(teams.clone()));
        teams
    }

    fn new(cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            projects: BTreeMap::new(),
            looked: HashSet::new(),
            unread: Vec::new(),
            repeats: Vec::new(),
            client_id: new_id(),
            config: None,
            rows: None,
            connected: false,
            clock: None,
            _live: cx.observe_global::<Live>(Self::follow),
            _refresh: cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(REFRESH).await;
                    if this.update(cx, Self::refresh_all).is_err() {
                        break;
                    }
                }
            }),
        };
        this.follow(cx);
        this
    }

    /// Runs the teams of a project that a page shows, also when it has none yet.
    pub fn open(&mut self, project_id: &str, root: &str, cx: &mut Context<Self>) {
        if !self.projects.contains_key(project_id) {
            let project = Project {
                runtime: Runtime::new(project_id, root, now_ms(), new_id),
                root: root.to_owned(),
                threads: HashMap::new(),
                version: 0,
                was_ready: false,
                read_at: 0,
                older: Vec::new(),
                cleared: Vec::new(),
                handled: HashSet::new(),
            };
            self.projects.insert(project_id.to_owned(), project);
            self.tell_facts(project_id, cx);
        }
        self.read(project_id, cx);
    }

    /// Reads a project's document, again when it was read before.
    pub fn read(&mut self, project_id: &str, cx: &mut Context<Self>) {
        let Some(project) = self.projects.get_mut(project_id) else {
            return;
        };
        if !self.connected {
            return;
        }
        project.read_at = now_ms();
        self.run(project_id, cx, |runtime, now| {
            if runtime.is_ready() {
                runtime.refresh(now);
            } else {
                runtime.open(now);
            }
        });
    }

    fn refresh_all(&mut self, cx: &mut Context<Self>) {
        for id in std::mem::take(&mut self.unread) {
            self.looked.remove(&id);
        }
        let before = now_ms() - REFRESH_MS / 2;
        let due: Vec<String> = self
            .projects
            .iter()
            .filter(|(_, project)| project.read_at < before)
            .map(|(id, _)| id.clone())
            .collect();
        for id in due {
            self.read(&id, cx);
        }
        self.follow(cx);
    }

    fn runtime(&self, project_id: &str) -> Option<&Runtime> {
        self.projects
            .get(project_id)
            .map(|project| &project.runtime)
            .filter(|runtime| runtime.is_ready())
    }

    /// The document of a project, once it was read.
    pub fn document(&self, project_id: &str) -> Option<Value> {
        self.runtime(project_id)?
            .read(|state| serde_json::to_value(state).ok())
    }

    /// The documents that were read, by project.
    pub fn documents(&self) -> Vec<(String, Value)> {
        let projects = self.projects.keys();
        projects
            .filter_map(|id| Some((id.clone(), self.document(id)?)))
            .collect()
    }

    /// The runner, once the app has started it.
    pub fn running(cx: &App) -> Option<Entity<Self>> {
        cx.try_global::<Running>().map(|running| running.0.clone())
    }

    /// Whether this app follows a project's document.
    pub fn runs(&self, project_id: &str) -> bool {
        self.runtime(project_id).is_some()
    }

    pub fn has_unsaved(&self, project_id: &str) -> bool {
        self.runtime(project_id).is_some_and(Runtime::has_unsaved)
    }

    pub fn older(&self, project_id: &str) -> &[String] {
        self.projects
            .get(project_id)
            .map_or(&[], |project| &project.older)
    }

    /// Changes a project's document. `false` when the change gives no document that can be kept.
    pub fn edit(
        &mut self,
        project_id: &str,
        edit: impl FnOnce(&mut Value),
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(mut doc) = self.document(project_id) else {
            return false;
        };
        edit(&mut doc);
        let Ok(edited) = serde_json::from_value::<State>(doc) else {
            return false;
        };
        self.run(project_id, cx, |runtime, now| {
            let is_new = |id: &str| runtime.read(|state| state.group(id).is_none());
            let new: Vec<String> = edited
                .groups
                .iter()
                .filter(|group| is_new(&group.id))
                .map(|group| group.id.clone())
                .collect();
            for id in &new {
                runtime.add_team(id, now, |_| {});
            }
            let resumed: Vec<String> = runtime.read(|state| {
                let was_paused = |id: &str| state.agent(id).is_some_and(|it| it.paused_by_user);
                let agents = edited.agents.iter();
                agents
                    .filter(|agent| !agent.paused_by_user && was_paused(&agent.id))
                    .map(|agent| agent.id.clone())
                    .collect()
            });
            runtime.edit(now, |state| *state = edited);
            for id in &resumed {
                runtime.resume_member(id, now);
            }
        });
        true
    }

    /// Lets something happen in a project that was read.
    pub fn act(
        &mut self,
        project_id: &str,
        act: impl FnOnce(&Runtime, i64),
        cx: &mut Context<Self>,
    ) {
        if self.runtime(project_id).is_some() {
            self.run(project_id, cx, act);
        }
    }

    fn run(&mut self, project_id: &str, cx: &mut Context<Self>, act: impl FnOnce(&Runtime, i64)) {
        let Some(project) = self.projects.get(project_id) else {
            return;
        };
        act(&project.runtime, now_ms());
        self.carry_out(project_id, cx);
    }

    /// Does what a project's rules ask for, and follows the sessions they wait for.
    fn carry_out(&mut self, project_id: &str, cx: &mut Context<Self>) {
        let Some(project) = self.projects.get_mut(project_id) else {
            return;
        };
        let mut has_cleared = false;
        for effect in project.runtime.take_effects() {
            match effect {
                Effect::Call(id, call) => {
                    let caller = Caller {
                        project_id,
                        root: &project.root,
                        client_id: &self.client_id,
                    };
                    let (method, payload) = calls::request(&call, &caller);
                    send(
                        Repeat {
                            project_id: project_id.to_owned(),
                            id,
                            method,
                            payload,
                            repeats: 0,
                            session: None,
                        },
                        cx,
                    );
                }
                Effect::Tell(Notice::Cleared(members)) => {
                    project.cleared.extend(members);
                    has_cleared = true;
                }
                Effect::Tell(notice) => cx.emit(TeamEvent::Told {
                    project_id: project_id.to_owned(),
                    notice,
                }),
            }
        }
        let watched = project.runtime.watched();
        project.threads.retain(|id, _| watched.contains(id));
        let live = Live::get(cx);
        let mut opened = false;
        for id in watched {
            if !project.threads.contains_key(&id)
                && let Some(thread) = live.and_then(|live| live.open_thread(&id))
            {
                project.threads.insert(id, Followed { thread, seen: None });
                opened = true;
            }
        }
        let (version, ready) = (project.runtime.version(), project.runtime.is_ready());
        let changed = (project.version, project.was_ready) != (version, ready);
        if changed {
            (project.version, project.was_ready) = (version, ready);
            cx.emit(TeamEvent::Changed {
                project_id: project_id.to_owned(),
            });
        }
        cx.notify();
        if opened {
            // Its first state may be there already.
            self.look_at_threads(project_id, cx);
        }
        self.set_clock(cx);
        if has_cleared {
            self.clear_worktrees(project_id, cx);
        }
        if changed {
            self.sweep_sessions(project_id, cx);
        }
    }

    fn set_clock(&mut self, cx: &mut Context<Self>) {
        let due = self
            .projects
            .values()
            .filter_map(|project| project.runtime.next_due())
            .min();
        if self.clock.as_ref().map(|(due, _)| *due) == due {
            return;
        }
        self.clock = due.map(|due| {
            let wait = u64::try_from(due - now_ms()).unwrap_or_default();
            let ring = cx.spawn(async move |this, cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(wait))
                    .await;
                let _ = this.update(cx, |this, cx| {
                    this.clock = None;
                    let ids: Vec<String> = this.projects.keys().cloned().collect();
                    for id in ids {
                        this.run(&id, cx, |runtime, now| runtime.tick(now.max(due)));
                    }
                    this.set_clock(cx);
                });
            });
            (due, ring)
        });
    }

    fn answered(
        &mut self,
        mut call: Repeat,
        answer: Result<Value, DataError>,
        cx: &mut Context<Self>,
    ) {
        let lost = matches!(
            answer,
            Err(DataError::NotConnected
                | DataError::Rpc {
                    error: RpcError::Disconnected | RpcError::Interrupted,
                    ..
                })
        );
        if lost && calls::can_repeat(call.method) && call.repeats < MAX_REPEATS {
            call.repeats += 1;
            self.repeats.push(call);
            return;
        }
        if call.method == "teamWorkspace.get" {
            match &answer {
                Ok(answer) => {
                    if let Some(project) = self.projects.get_mut(&call.project_id) {
                        project.older = texts(answer, "olderMessages");
                    }
                }
                Err(error) => cx.emit(TeamEvent::Unread {
                    project_id: call.project_id.clone(),
                    error: Some(error.clone()),
                }),
            }
        }
        let is_first = call.method == "teamWorkspace.get" && !self.runs(&call.project_id);
        let was_read = answer.is_ok();
        let answer = answer.map_err(|error| CallError {
            workflow_locked: matches!(
                &error,
                DataError::Rpc { error: RpcError::Fail(failure), .. }
                    if text(failure, "reason") == "workflowLocked"
            ),
            message: reason(&error),
        });
        self.run(&call.project_id, cx, |runtime, now| {
            runtime.answer(call.id, answer, now);
        });
        if is_first && was_read && !self.runs(&call.project_id) {
            cx.emit(TeamEvent::Unread {
                project_id: call.project_id,
                error: None,
            });
        }
    }

    /// Tells the rules what the followed sessions say now.
    fn look_at_threads(&mut self, project_id: &str, cx: &mut Context<Self>) {
        let Some(project) = self.projects.get_mut(project_id) else {
            return;
        };
        let mut changed = Vec::new();
        for (id, followed) in &mut project.threads {
            let state = followed.thread.state();
            if session::has_news(followed.seen.as_deref(), &state) {
                if let Some(session) = session::read(&state) {
                    changed.push((id.clone(), session));
                }
                followed.seen = Some(state);
            }
        }
        if !changed.is_empty() {
            self.run(project_id, cx, |runtime, now| {
                for (id, session) in changed {
                    runtime.session(&id, session, now);
                }
            });
        }
    }

    /// Reads what [`Live`] has now. It runs on every change of the server's data.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let live = Live::get(cx);
        let connected = live.and_then(Live::connection) == Some(ConnectionStatus::Connected);
        let config = live.and_then(Live::server_config);
        let shell = live.and_then(Live::shell);
        let came_back = connected && !self.connected;
        self.connected = connected;
        if !connected {
            return;
        }
        let session = session_now(cx);
        let is_new = |call: &mut Repeat| match (&call.session, &session) {
            (Some(lost), Some(now)) => !Arc::ptr_eq(lost, now),
            _ => came_back,
        };
        let again: Vec<Repeat> = self.repeats.extract_if(.., is_new).collect();
        for call in again {
            send(call, cx);
        }
        if came_back {
            let ids: Vec<String> = self.projects.keys().cloned().collect();
            for id in ids {
                self.read(&id, cx);
            }
        }
        let snapshot = shell.as_ref().and_then(|shell| shell.snapshot.as_ref());
        let same_config = match (&self.config, &config) {
            (Some(held), Some(new)) => Arc::ptr_eq(held, new),
            (held, new) => held.is_none() && new.is_none(),
        };
        let same_rows = match (&self.rows, snapshot) {
            (Some(held), Some(new)) => Arc::ptr_eq(held, &new.threads),
            (_, new) => new.is_none(),
        };
        if !same_config || !same_rows {
            self.config = config;
            self.rows = snapshot.map(|snapshot| Arc::clone(&snapshot.threads));
            let ids: Vec<String> = self.projects.keys().cloned().collect();
            for id in ids {
                self.tell_facts(&id, cx);
                if !same_rows {
                    self.clear_worktrees(&id, cx);
                    self.sweep_sessions(&id, cx);
                }
            }
        }
        let ids: Vec<String> = self.projects.keys().cloned().collect();
        for id in ids {
            self.look_at_threads(&id, cx);
        }
        if holds(cx, READ)
            && let Some(snapshot) = snapshot
        {
            let new: Vec<(String, String)> = snapshot
                .projects
                .iter()
                .filter(|row| row.str("archivedAt").is_none() && !self.looked.contains(row.id()))
                .map(|row| {
                    let root = row.str("workspaceRoot").unwrap_or_default();
                    (row.id().to_owned(), root.to_owned())
                })
                .collect();
            for (id, root) in new {
                self.look_for_teams(id, root, cx);
            }
        }
    }

    /// Runs a project from now on when it has agents.
    fn look_for_teams(&mut self, project_id: String, root: String, cx: &mut Context<Self>) {
        self.looked.insert(project_id.clone());
        if self.projects.contains_key(&project_id) {
            return;
        }
        let payload = json!({ "projectId": project_id, "messagesPerConversation": 1 });
        live::call(cx, "teamWorkspace.get", payload, move |this, answer, cx| {
            let Ok(answer) = answer else {
                this.unread.push(project_id);
                return;
            };
            let raw = text(&answer, "state");
            let doc = document::parse(raw, &project_id);
            let holds = |doc: &Value, key| !list(doc, key).is_empty();
            if doc.is_some_and(|doc| holds(&doc, "agents") || holds(&doc, "deletedAgents")) {
                this.open(&project_id, &root, cx);
            }
        });
    }

    fn tell_facts(&self, project_id: &str, cx: &App) {
        let Some(project) = self.projects.get(project_id) else {
            return;
        };
        let entries = match &self.config {
            Some(config) => providers::from_config(config, project_id),
            None => Vec::new(),
        };
        let compacts = |entry: &providers::Provider| {
            let commands = self.config.iter().flat_map(|config| {
                let mut all = list(config, "providers").iter();
                let own = all.find(|provider| text(provider, "instanceId") == entry.id);
                own.map(|provider| list(provider, "slashCommands"))
                    .unwrap_or_default()
            });
            commands.into_iter().any(|it| text(it, "name") == "compact")
        };
        let mut efforts = HashMap::new();
        for entry in &entries {
            for model in &entry.models {
                let values = json!({ "providerInstanceId": entry.id, "model": model.slug });
                if let Some(option) = form::effort_options(&entries, &values) {
                    let ids = list(option, "options").iter();
                    efforts.insert(
                        (entry.id.clone(), model.slug.clone()),
                        (
                            text(option, "id").to_owned(),
                            ids.map(|it| text(it, "id").to_owned()).collect(),
                        ),
                    );
                }
            }
        }
        project.runtime.set_facts(Facts {
            cannot_compact: entries
                .iter()
                .filter(|entry| !compacts(entry))
                .map(|entry| entry.id.clone())
                .collect(),
            harness: entries.first().map(|entry| Harness {
                id: entry.id.clone(),
                label: entry.label.clone(),
                model: entry
                    .models
                    .first()
                    .map(|model| model.slug.clone())
                    .unwrap_or_default(),
            }),
            efforts,
            folders: self
                .rows
                .iter()
                .flat_map(|rows| rows.iter())
                .filter(|row| {
                    row.str("projectId") == Some(project_id) && !flag(row.value(), "deleted")
                })
                .map(|row| {
                    let folder = row.str("worktreePath").map(str::to_owned);
                    (row.id().to_owned(), folder)
                })
                .collect(),
        });
        project.runtime.set_can_operate(holds(cx, OPERATE));
    }
}

fn session_now(cx: &App) -> Option<Arc<Session>> {
    let data = Live::get(cx)?.data()?;
    data.environment(None).ok()?.session()
}

fn send(mut call: Repeat, cx: &mut Context<Teams>) {
    call.session = session_now(cx);
    let payload = call.payload.clone();
    live::call(
        cx,
        call.method,
        payload,
        move |this: &mut Teams, answer, cx| {
            this.answered(call, answer, cx);
        },
    );
}
