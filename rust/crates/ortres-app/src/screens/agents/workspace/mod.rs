//! The team workspace that every page under `/agents` shows and changes.
//!
//! The server keeps one JSON document per project and has no feed for it. This reads it when a
//! page opens, when a thread changes and once a minute. An edit is shown at once and kept until
//! the server has it: when another client saved first, it runs again on the newer document.

pub mod access;
pub mod board_edits;
pub mod cards;
pub mod catalog;
pub mod document;
pub mod edits;
pub mod form;
pub mod lock;
pub mod messages;
pub mod profiles;
pub mod providers;
pub mod queue;
pub mod rules;
pub mod runs;
pub mod team_form;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
pub mod workflow;

use std::collections::{BTreeMap, HashMap};
use std::hash::{BuildHasher, Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui_kit::*;
use ortres_client::connection::{ConnectionStatus, RpcError};
use serde_json::{Value, json};

use self::document::{list, some_text, text};
use crate::data::{DataError, PermissionStatus};
use crate::live::{self, Live};

const PROJECT_PREFERENCE: &str = "ortres:agents-workspace-project:v1";
const PROJECT_KEY_PREFIX: &str = "local:";
const MESSAGE_PAGE: u32 = 60;
const OLDER_PAGE: u32 = 40;
const REFRESH: Duration = Duration::from_secs(60);
const THREAD_CHANGE_DELAY: Duration = Duration::from_secs(2);
const MAX_SAVE_ATTEMPTS: u32 = 5;
const CANCEL_REASON: &str = "Cancelled by the team manager";
const OPERATE: &str = "orchestration:operate";

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| i64::try_from(elapsed.as_millis()).ok())
        .unwrap_or_default()
}

pub fn iso(ms: i64) -> String {
    crate::screens::snooze::iso_from_ms(ms)
}

pub fn iso_now() -> String {
    iso(now_ms())
}

fn random() -> u64 {
    // The keys of a new `RandomState` come from the system's random source.
    std::collections::hash_map::RandomState::new().hash_one(0u8)
}

/// An id for a new agent, team, link or task (`newId`).
pub fn new_id() -> String {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!("agent-{:x}-{sequence}-{:x}", now_ms(), random())
}

/// A version 4 UUID for a command.
pub fn command_id() -> String {
    let high = random() & 0xffff_ffff_ffff_0fff | 0x4000;
    let low = random() & 0x3fff_ffff_ffff_ffff | 0x8000_0000_0000_0000;
    format!(
        "{:08x}-{:04x}-{:04x}-{:04x}-{:012x}",
        high >> 32,
        high >> 16 & 0xffff,
        high & 0xffff,
        low >> 48,
        low & 0xffff_ffff_ffff
    )
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Project {
    pub id: String,
    pub title: String,
    pub root: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Conversation {
    Team(String),
    Agent(String),
}

impl Conversation {
    pub fn id(&self) -> &str {
        match self {
            Self::Team(id) | Self::Agent(id) => id,
        }
    }

    pub fn path(&self) -> String {
        match self {
            Self::Team(id) => format!("/agents?team={id}"),
            Self::Agent(id) => format!("/agents?agent={id}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Phase {
    /// There is no server, or it does not answer.
    Disconnected,
    Loading,
    /// This client may not read team workspaces.
    NoPermission,
    Failed(SharedString),
    NoProject,
    Ready,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Moved {
    Done,
    /// A member still runs, so the team stays.
    Running,
    Failed,
}

type Edit = Rc<dyn Fn(&mut Value)>;

/// What a thread row says about its run, as `threadRuntimeIsActive` and the request flags do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Activity {
    Running,
    NeedsYou,
    Failed,
    Idle,
}

pub fn thread_activity(thread: &Value) -> Activity {
    let asks = thread
        .get("pendingRuntimeRequest")
        .and_then(|request| some_text(request, "kind"))
        .is_some_and(|kind| kind != "auth_refresh");
    if asks {
        return Activity::NeedsYou;
    }
    match text(thread, "status") {
        "preparing" | "queued" | "starting" | "running" | "waiting" => Activity::Running,
        "failed" => Activity::Failed,
        _ => Activity::Idle,
    }
}

pub struct Workspace {
    projects: Vec<Project>,
    project: Option<Project>,
    phase: Phase,
    /// The document with every edit on it.
    doc: Arc<Value>,
    revision: Option<Value>,
    /// Edits that the server does not have yet, oldest first.
    pending: Vec<Edit>,
    saving: bool,
    reading: bool,
    save_error: Option<SharedString>,
    /// Set when the server refused a workflow change because the team is working.
    locked: Option<SharedString>,
    others: BTreeMap<String, Arc<Value>>,
    /// Messages before the page the document holds, by conversation.
    older: HashMap<String, Older>,
    /// The conversations that have older messages on the server.
    paged: Vec<String>,
    threads: Arc<Vec<ortres_client::store::Row>>,
    threads_seen: u64,
    providers: Arc<Vec<providers::Provider>>,
    config: Option<Arc<Value>>,
    catalog: catalog::Catalog,
    profiles: profiles::Profiles,
    selection: Option<Conversation>,
    /// Messages that were typed and not sent, by conversation.
    drafts: HashMap<String, String>,
    can_operate: bool,
    connected: bool,
    /// Rises with every read, so an answer for another project is dropped.
    generation: u64,
    refresh_soon: Option<Task<()>>,
    /// Names this app to the server among the clients that run team requests.
    client_id: String,
    _live: Option<Subscription>,
    _timer: Option<Task<()>>,
}

/// What one part of the page asks of the page around it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PageEvent {
    /// Open an agent's settings window.
    OpenDetails(String),
    /// Show a member's session in place of the team chat.
    OpenSession(String),
    /// Go back from a session to the conversation.
    CloseSession,
    /// Open the panel on the right, at the rule that has this id.
    EditRule(String),
    CloseOverview,
    OpenTasks,
    /// Open the workflow designer of the team.
    DesignWorkflow,
    /// Ask, then delete the team or the agent.
    Delete(Conversation),
    /// Open the conversation of an agent.
    OpenAgent(String),
    /// Show this session of the open agent.
    OpenThread(String),
    /// Say that something went wrong, and why.
    Failed(String, String),
}

impl EventEmitter<PageEvent> for Workspace {}

#[derive(Default)]
pub struct Older {
    pub messages: Vec<Value>,
    pub loading: bool,
    pub done: bool,
}

struct Shared(WeakEntity<Workspace>);

impl Global for Shared {}

impl Workspace {
    /// The one workspace of the open pages. It ends with the last page that holds it.
    pub fn shared(cx: &mut App) -> Entity<Self> {
        if let Some(shared) = cx
            .try_global::<Shared>()
            .and_then(|shared| shared.0.upgrade())
        {
            return shared;
        }
        let workspace = cx.new(Self::live);
        cx.set_global(Shared(workspace.downgrade()));
        workspace
    }

    fn bare() -> Self {
        Self {
            projects: Vec::new(),
            project: None,
            phase: Phase::Disconnected,
            doc: Arc::new(document::empty("")),
            revision: None,
            pending: Vec::new(),
            saving: false,
            reading: false,
            save_error: None,
            locked: None,
            others: BTreeMap::new(),
            older: HashMap::new(),
            paged: Vec::new(),
            threads: Arc::default(),
            threads_seen: 0,
            providers: Arc::default(),
            config: None,
            catalog: catalog::Catalog::default(),
            profiles: profiles::Profiles::default(),
            selection: None,
            drafts: HashMap::new(),
            can_operate: true,
            connected: false,
            generation: 0,
            refresh_soon: None,
            client_id: command_id(),
            _live: None,
            _timer: None,
        }
    }

    fn live(cx: &mut Context<Self>) -> Self {
        let mut this = Self::bare();
        this._live = Some(cx.observe_global::<Live>(Self::follow));
        this._timer = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(REFRESH).await;
                if this
                    .update(cx, |this, cx| {
                        this.read(cx);
                        this.read_others(cx);
                    })
                    .is_err()
                {
                    break;
                }
            }
        }));
        this.follow(cx);
        this
    }

    /// The recorded workspace, for pictures and tests. Edits stay in memory.
    pub fn recorded(recorded: &Value) -> Self {
        let mut this = Self::bare();
        this.projects = list(recorded, "projects")
            .iter()
            .map(|project| Project {
                id: text(project, "id").to_owned(),
                title: text(project, "title").to_owned(),
                root: text(project, "workspaceRoot").to_owned(),
            })
            .collect();
        this.project = this.projects.first().cloned();
        let id = this.project_id().to_owned();
        this.doc = Arc::new(
            document::parse(&recorded["workspace"].to_string(), &id)
                .unwrap_or_else(|| document::empty(&id)),
        );
        this.providers = Arc::new(providers::from_config(&recorded["config"], &id));
        this.config = Some(Arc::new(recorded["config"].clone()));
        this.catalog = catalog::Catalog::recorded(list(&recorded["marketplace"], "items"));
        this.threads = Arc::new(
            list(recorded, "threads")
                .iter()
                .cloned()
                .map(ortres_client::store::Row::from)
                .collect(),
        );
        this.phase = Phase::Ready;
        this
    }

    /// Opens a conversation of the recorded workspace.
    pub fn show(&mut self, conversation: Option<Conversation>) {
        self.selection = conversation;
    }

    /// Shows one of the states without a workspace, for pictures and tests.
    pub fn show_phase(&mut self, phase: Phase) {
        self.phase = phase;
    }

    pub fn phase(&self) -> &Phase {
        &self.phase
    }

    pub fn doc(&self) -> &Value {
        &self.doc
    }

    /// The document as it is now, to hold on to while the app is in use.
    pub fn held_doc(&self) -> Arc<Value> {
        self.doc.clone()
    }

    pub fn project(&self) -> Option<&Project> {
        self.project.as_ref()
    }

    pub fn projects(&self) -> &[Project] {
        &self.projects
    }

    fn project_id(&self) -> &str {
        self.project
            .as_ref()
            .map_or("", |project| project.id.as_str())
    }

    pub fn providers(&self) -> &[providers::Provider] {
        &self.providers
    }

    pub fn config(&self) -> Option<&Value> {
        self.config.as_deref()
    }

    pub fn catalog(&self) -> &catalog::Catalog {
        &self.catalog
    }

    /// Reads the Marketplace items once.
    pub fn load_catalog(&mut self, cx: &mut Context<Self>) {
        if !self.catalog.was_asked() {
            self.reload_catalog(cx);
        }
    }

    pub fn reload_catalog(&mut self, cx: &mut Context<Self>) {
        if self._live.is_none() || self.catalog.is_loading() {
            return;
        }
        self.catalog.start();
        live::call(cx, "marketplace.list", json!({}), |this, answer, cx| {
            this.catalog
                .finish(answer.map_err(|error| error.to_string().into()));
            cx.notify();
        });
        cx.notify();
    }

    /// Whether an edit is still on its way to the server.
    pub fn is_saving(&self) -> bool {
        self.saving
    }

    pub fn other(&self, project_id: &str) -> Option<&Value> {
        self.others.get(project_id).map(Arc::as_ref)
    }

    pub fn threads(&self) -> impl Iterator<Item = &Value> {
        self.threads.iter().map(ortres_client::store::Row::value)
    }

    pub fn thread(&self, id: &str) -> Option<&Value> {
        self.threads().find(|thread| text(thread, "id") == id)
    }

    /// Whether an open question or approval waits in the member's session.
    pub fn waits_for_you(&self, agent: &Value) -> bool {
        some_text(agent, "threadId")
            .and_then(|id| self.thread(id))
            .is_some_and(|thread| thread_activity(thread) == Activity::NeedsYou)
    }

    pub fn can_edit(&self) -> bool {
        self.can_operate && self.phase == Phase::Ready
    }

    pub fn can_operate(&self) -> bool {
        self.can_operate
    }

    pub fn save_error(&self) -> Option<&SharedString> {
        self.save_error.as_ref()
    }

    pub fn locked(&self) -> Option<&SharedString> {
        self.locked.as_ref()
    }

    pub fn dismiss_locked(&mut self, cx: &mut Context<Self>) {
        self.locked = None;
        cx.notify();
    }

    /// `resolveWorkspaceConversation`: nothing takes the place of a selection that is gone.
    pub fn selection(&self) -> Option<&Conversation> {
        let selection = self.selection.as_ref()?;
        let shown = match selection {
            Conversation::Team(id) => {
                document::group(&self.doc, id).is_some_and(|group| !document::is_deleted(group))
            }
            Conversation::Agent(id) => document::agent(&self.doc, id)
                .is_some_and(|agent| document::is_visible_agent(&self.doc, agent)),
        };
        shown.then_some(selection)
    }

    pub fn select(&mut self, selection: Option<Conversation>, cx: &mut Context<Self>) {
        if self.selection != selection {
            self.selection = selection;
            cx.notify();
        }
    }

    pub fn select_project(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(project) = self.projects.iter().find(|project| project.id == id) else {
            return;
        };
        let project = project.clone();
        let key = format!("{PROJECT_KEY_PREFIX}{id}");
        if self._live.is_some()
            && let Err(error) =
                live::save_preferences(cx, &[(PROJECT_PREFERENCE, Value::String(key))])
        {
            self.save_error = Some(error.to_string().into());
        }
        self.open_project(Some(project), cx);
    }

    /// Reads what [`Live`] has now. It runs on every change of the server's data.
    fn follow(&mut self, cx: &mut Context<Self>) {
        let live = Live::get(cx);
        let connected = live.and_then(Live::connection) == Some(ConnectionStatus::Connected);
        let permission = live
            .and_then(Live::data)
            .and_then(|data| data.status(None).ok())
            .map(|status| status.permission);
        let shell = live.and_then(Live::shell);
        let config = live.and_then(Live::server_config);
        let remembered = live
            .and_then(|live| some_text(live.preferences().values(), PROJECT_PREFERENCE))
            .and_then(|key| key.strip_prefix(PROJECT_KEY_PREFIX))
            .map(str::to_owned);
        let scope = |scope: &str| match &permission {
            Some(PermissionStatus::Granted(held)) => held.iter().any(|held| held == scope),
            _ => true,
        };
        let (can_read, can_operate) = (scope("orchestration:read"), scope(OPERATE));

        let mut changed = self.can_operate != can_operate;
        self.can_operate = can_operate;
        if let Some(snapshot) = shell.as_ref().and_then(|shell| shell.snapshot.as_ref()) {
            let projects: Vec<Project> = snapshot
                .projects
                .iter()
                .filter(|project| project.str("archivedAt").is_none())
                .map(|project| Project {
                    id: project.id().to_owned(),
                    title: project.str("title").unwrap_or_default().to_owned(),
                    root: project.str("workspaceRoot").unwrap_or_default().to_owned(),
                })
                .collect();
            if self.projects != projects {
                self.projects = projects;
                changed = true;
            }
            if !Arc::ptr_eq(&self.threads, &snapshot.threads) {
                self.threads = Arc::clone(&snapshot.threads);
                changed |= self.threads_changed(cx);
            }
        }
        let same_config = match (&self.config, &config) {
            (Some(held), Some(new)) => Arc::ptr_eq(held, new),
            (_, None) => true,
            (None, Some(_)) => false,
        };
        if !same_config {
            self.config = config;
            self.read_providers();
            changed = true;
        }

        let project = remembered
            .and_then(|id| self.projects.iter().find(|project| project.id == id))
            .or_else(|| self.projects.first())
            .cloned();
        if !connected && self.phase != Phase::Ready {
            changed |= self.set_phase(Phase::Disconnected);
        } else if !can_read {
            changed |= self.set_phase(Phase::NoPermission);
        } else if connected && project != self.project {
            self.open_project(project, cx);
            return;
        } else if connected
            && self.project.is_none()
            && shell.is_some_and(|it| it.snapshot.is_some())
        {
            changed |= self.set_phase(Phase::NoProject);
        } else if connected && self.phase == Phase::Disconnected {
            changed |= self.set_phase(Phase::Loading);
            self.read(cx);
        } else if connected && !self.connected && !self.pending.is_empty() && !self.saving {
            self.save(0, cx);
        }
        self.connected = connected;
        if changed {
            cx.notify();
        }
    }

    fn read_providers(&mut self) {
        if let Some(config) = &self.config {
            self.providers = Arc::new(providers::from_config(config, self.project_id()));
        }
    }

    fn set_phase(&mut self, phase: Phase) -> bool {
        let changed = self.phase != phase;
        self.phase = phase;
        changed
    }

    /// Whether a thread changed in a way these pages show. The team's own client writes the
    /// document after such a change, so it is read again a moment later.
    fn threads_changed(&mut self, cx: &mut Context<Self>) -> bool {
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for thread in self.threads() {
            for key in [
                "id",
                "status",
                "title",
                "agentProfileId",
                "archivedAt",
                "deletedAt",
            ] {
                text(thread, key).hash(&mut hasher);
            }
            thread
                .get("pendingRuntimeRequest")
                .map(|request| text(request, "kind"))
                .hash(&mut hasher);
        }
        let seen = hasher.finish();
        if seen == self.threads_seen {
            return false;
        }
        self.threads_seen = seen;
        if self.phase == Phase::Ready && self.refresh_soon.is_none() {
            self.refresh_soon = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(THREAD_CHANGE_DELAY).await;
                let _ = this.update(cx, |this, cx| {
                    this.refresh_soon = None;
                    this.read(cx);
                });
            }));
        }
        true
    }

    fn open_project(&mut self, project: Option<Project>, cx: &mut Context<Self>) {
        if self.project == project {
            return;
        }
        if let Some(left) = self.project.take()
            && self.phase == Phase::Ready
        {
            self.others.insert(left.id, Arc::clone(&self.doc));
        }
        self.phase = if project.is_some() {
            Phase::Loading
        } else {
            Phase::NoProject
        };
        self.project = project;
        self.doc = Arc::new(document::empty(self.project_id()));
        self.revision = None;
        self.pending.clear();
        self.saving = false;
        self.reading = false;
        self.save_error = None;
        self.older.clear();
        self.generation += 1;
        self.read_providers();
        self.read(cx);
        self.read_others(cx);
        cx.notify();
    }

    pub fn reload(&mut self, cx: &mut Context<Self>) {
        if matches!(self.phase, Phase::Failed(_)) {
            self.phase = Phase::Loading;
            cx.notify();
        }
        self.read(cx);
    }

    /// Reads every folder's workspace again, behind what is held.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.read(cx);
        self.read_others(cx);
    }

    fn read(&mut self, cx: &mut Context<Self>) {
        // A save answers with the new revision, so a read beside it would only be thrown away.
        if self.project.is_none() || self._live.is_none() || self.saving || self.reading {
            return;
        }
        self.reading = true;
        let generation = self.generation;
        let payload = json!({
            "projectId": self.project_id(),
            "messagesPerConversation": MESSAGE_PAGE,
        });
        live::call(cx, "teamWorkspace.get", payload, move |this, answer, cx| {
            if this.generation != generation {
                return;
            }
            this.reading = false;
            match answer {
                Ok(answer) => this.take(&answer, cx),
                Err(DataError::NotConnected | DataError::NoActiveEnvironment)
                    if this.phase != Phase::Ready =>
                {
                    this.phase = Phase::Disconnected;
                }
                Err(DataError::PermissionRequired { .. } | DataError::Authorization { .. }) => {
                    this.phase = Phase::NoPermission;
                }
                // The document on screen stays; the next read tries again.
                Err(_) if this.phase == Phase::Ready => return,
                Err(error) => this.phase = Phase::Failed(error.to_string().into()),
            }
            cx.notify();
        });
    }

    /// Puts the server's document under the edits that it does not have yet.
    fn take(&mut self, answer: &Value, cx: &mut Context<Self>) {
        let doc = match answer.get("state").and_then(Value::as_str) {
            None => Some(document::empty(self.project_id())),
            Some(raw) => document::parse(raw, self.project_id()),
        };
        let Some(mut doc) = doc else {
            // Saving now would write over a document this app cannot read.
            self.phase = Phase::Failed(super::strings::UNREADABLE.into());
            return;
        };
        for edit in &self.pending {
            edit(&mut doc);
        }
        self.doc = Arc::new(doc);
        self.revision = answer.get("revision").cloned().filter(|it| !it.is_null());
        self.paged = document::texts(answer, "olderMessages");
        self.phase = Phase::Ready;
        if !self.pending.is_empty() {
            self.save(0, cx);
        }
    }

    fn read_others(&mut self, cx: &mut Context<Self>) {
        if self._live.is_none() {
            return;
        }
        let current = self.project_id().to_owned();
        for project in self.projects.clone() {
            if project.id == current {
                continue;
            }
            let payload = json!({ "projectId": project.id, "messagesPerConversation": 1 });
            live::call(cx, "teamWorkspace.get", payload, move |this, answer, cx| {
                let doc = answer.ok().and_then(|answer| {
                    document::parse(answer.get("state")?.as_str()?, &project.id)
                });
                // A folder that could not be read keeps what was last seen of it.
                if let Some(doc) = doc {
                    this.others.insert(project.id, Arc::new(doc));
                    cx.notify();
                }
            });
        }
    }

    /// Changes the document here and on the server.
    pub fn edit(&mut self, edit: impl Fn(&mut Value) + 'static, cx: &mut Context<Self>) {
        if !self.can_edit() {
            return;
        }
        let mut doc = (*self.doc).clone();
        edit(&mut doc);
        if doc == *self.doc {
            return;
        }
        self.doc = Arc::new(doc);
        self.pending.push(Rc::new(edit));
        cx.notify();
        if self._live.is_some() && !self.saving {
            self.save(0, cx);
        }
    }

    pub fn update_agent(&mut self, id: &str, patch: Value, cx: &mut Context<Self>) {
        let id = id.to_owned();
        self.edit(move |doc| edits::update_agent(doc, &id, &patch), cx);
    }

    pub fn update_group(&mut self, id: &str, patch: Value, cx: &mut Context<Self>) {
        let id = id.to_owned();
        self.edit(move |doc| edits::update_group(doc, &id, &patch), cx);
    }

    pub fn retry_save(&mut self, cx: &mut Context<Self>) {
        self.save_error = None;
        if !self.saving && !self.pending.is_empty() {
            self.save(0, cx);
        }
        cx.notify();
    }

    fn save(&mut self, attempt: u32, cx: &mut Context<Self>) {
        self.saving = true;
        let generation = self.generation;
        let sent = self.pending.len();
        let mut payload = json!({
            "projectId": self.project_id(),
            "state": self.doc.to_string(),
        });
        if let Some(revision) = &self.revision {
            payload["revision"] = revision.clone();
        }
        live::call(
            cx,
            "teamWorkspace.save",
            payload,
            move |this, answer, cx| {
                if this.generation != generation {
                    return;
                }
                match answer {
                    Ok(answer) => {
                        this.saving = false;
                        this.save_error = None;
                        this.pending.drain(..sent.min(this.pending.len()));
                        this.revision = answer.get("revision").cloned().filter(|it| !it.is_null());
                        if !this.pending.is_empty() {
                            this.save(0, cx);
                        }
                    }
                    Err(error) => this.save_failed(attempt, &error, cx),
                }
                cx.notify();
            },
        );
    }

    fn save_failed(&mut self, attempt: u32, error: &DataError, cx: &mut Context<Self>) {
        let message = match error {
            DataError::Rpc { error, .. } => error.to_string(),
            error => error.to_string(),
        };
        let locked = matches!(
            error,
            DataError::Rpc { error: RpcError::Fail(failure), .. }
                if text(failure, "reason") == "workflowLocked"
        );
        if locked {
            self.pending.clear();
            self.saving = false;
            self.locked = Some(message.into());
            self.read(cx);
        } else if message.contains("revision") && attempt < MAX_SAVE_ATTEMPTS {
            self.save_again(attempt + 1, cx);
        } else {
            self.saving = false;
            self.save_error = Some(message.into());
        }
    }

    /// Another client saved first: the edits go on its document, and that is saved.
    fn save_again(&mut self, attempt: u32, cx: &mut Context<Self>) {
        let generation = self.generation;
        let payload = json!({
            "projectId": self.project_id(),
            "messagesPerConversation": MESSAGE_PAGE,
        });
        live::call(cx, "teamWorkspace.get", payload, move |this, answer, cx| {
            if this.generation != generation {
                return;
            }
            let read = answer.ok().and_then(|answer| {
                let doc = match answer.get("state").and_then(Value::as_str) {
                    None => document::empty(this.project_id()),
                    Some(raw) => document::parse(raw, this.project_id())?,
                };
                Some((doc, answer.get("revision").cloned()))
            });
            let Some((mut doc, revision)) = read else {
                this.saving = false;
                this.save_error = Some(SharedString::default());
                cx.notify();
                return;
            };
            for edit in &this.pending {
                edit(&mut doc);
            }
            this.doc = Arc::new(doc);
            this.revision = revision.filter(|it| !it.is_null());
            this.save(attempt, cx);
            cx.notify();
        });
    }

    /// The messages of a conversation, with the older ones that were asked for first.
    pub fn messages(&self, conversation: &str) -> Vec<&Value> {
        let page = document::messages(&self.doc, conversation);
        let first = page.first().map(|message| text(message, "id"));
        let older = self
            .older
            .get(conversation)
            .map(|older| older.messages.as_slice())
            .unwrap_or_default();
        older
            .iter()
            .take_while(|message| Some(text(message, "id")) != first)
            .chain(page)
            .collect()
    }

    pub fn draft(&self, conversation: &str) -> &str {
        self.drafts.get(conversation).map_or("", String::as_str)
    }

    pub fn keep_draft(&mut self, conversation: &str, draft: &str) {
        self.drafts
            .insert(conversation.to_owned(), draft.to_owned());
    }

    /// The user's message to a team; `to` gets it with the others that wait
    /// (`queueGroupMessage`).
    pub fn post(&mut self, team: &str, to: Option<String>, words: String, cx: &mut Context<Self>) {
        let (team, id, at) = (team.to_owned(), command_id(), iso_now());
        self.edit(
            move |doc| messages::post(doc, &team, to.as_deref(), &id, &at, &words),
            cx,
        );
    }

    /// Stops all that a team does now (`stopTeam`).
    pub fn stop_team(&mut self, team: &str, cx: &mut Context<Self>) {
        let ids: Vec<String> = list(&self.doc, "groupRequests")
            .iter()
            .filter(|request| {
                text(request, "groupId") == team
                    && text(request, "status") == "running"
                    && request.get("interrupted").is_none()
            })
            .map(|request| text(request, "id").to_owned())
            .collect();
        for id in ids {
            self.stop_request(&id, true, cx);
        }
    }

    /// Takes a team with its chats and tasks to another project, once the edits here are saved
    /// (`moveTeamToProject`).
    pub fn move_team(
        &mut self,
        team: &str,
        to: &str,
        done: impl FnOnce(&mut Self, Moved, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.saving || !self.pending.is_empty() || self._live.is_none() {
            done(self, Moved::Failed, cx);
            return;
        }
        let payload = json!({
            "fromProjectId": self.project_id(),
            "toProjectId": to,
            "groupId": team,
        });
        live::call(cx, "teamWorkspace.moveTeam", payload, |this, answer, cx| {
            let moved = match answer {
                Ok(answer) if answer["moved"] == true => Moved::Done,
                Ok(answer) if text(&answer, "reason") == "team-running" => Moved::Running,
                _ => Moved::Failed,
            };
            done(this, moved, cx);
        });
    }

    /// Whether the server may hold messages before the ones here.
    pub fn has_older(&self, conversation: &str) -> bool {
        match self.older.get(conversation) {
            Some(older) => !older.done && !older.loading,
            None => self.paged.iter().any(|id| id == conversation),
        }
    }

    pub fn load_older(&mut self, conversation: &str, cx: &mut Context<Self>) {
        if self._live.is_none() || !self.has_older(conversation) {
            return;
        }
        let Some(before) = self
            .messages(conversation)
            .first()
            .map(|message| text(message, "id").to_owned())
        else {
            return;
        };
        self.older
            .entry(conversation.to_owned())
            .or_default()
            .loading = true;
        let generation = self.generation;
        let conversation = conversation.to_owned();
        let payload = json!({
            "projectId": self.project_id(),
            "messagesWindow": {
                "conversationId": conversation,
                "before": before,
                "limit": OLDER_PAGE,
            },
        });
        live::call(cx, "teamWorkspace.get", payload, move |this, answer, cx| {
            if this.generation != generation {
                return;
            }
            let page: Option<Vec<Value>> = answer.ok().and_then(|answer| {
                let page = answer.get("messages")?.get(&conversation)?;
                page.as_array().cloned()
            });
            let held: Vec<Value> = this.messages(&conversation).into_iter().cloned().collect();
            let older = this.older.entry(conversation).or_default();
            older.loading = false;
            if let Some(mut page) = page {
                older.done = page.len() < OLDER_PAGE as usize;
                page.extend(held);
                older.messages = page;
            }
            cx.notify();
        });
    }

    /// `completeTeamTask`: marks a member's task as done and frees the member.
    pub fn complete_task(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.can_edit() {
            return;
        }
        let stops = board_edits::stops_of_completing(&self.doc, id);
        let (id, at) = (id.to_owned(), iso_now());
        self.edit(move |doc| board_edits::complete(doc, &id, &at), cx);
        for request in stops.requests {
            self.release_request(&request, cx);
        }
        for thread in stops.threads {
            self.stop_thread(&thread, None, cx);
        }
    }

    /// `returnTeamCard`: takes a card back to To do.
    pub fn take_card_back(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.can_edit() {
            return;
        }
        let stops = board_edits::stops_of_returning(&self.doc, id);
        let (id, at, note) = (id.to_owned(), iso_now(), new_id());
        self.edit(move |doc| board_edits::take_back(doc, &id, &at, &note), cx);
        for thread in stops.threads {
            self.stop_thread(&thread, Some(CANCEL_REASON), cx);
        }
    }

    /// Tells the server that a team request is over, so no client waits for it.
    fn release_request(&self, request_id: &str, cx: &mut Context<Self>) {
        if self._live.is_none() {
            return;
        }
        let payload = json!({
            "projectId": self.project_id(),
            "requestId": request_id,
            "clientId": self.client_id,
            "settled": true,
        });
        live::call(cx, "teamWorkspace.releaseRequest", payload, |_, _, _| {});
    }

    fn stop_thread(&self, thread_id: &str, reason: Option<&str>, cx: &mut Context<Self>) {
        let mut command = json!({
            "type": "thread.stop",
            "commandId": command_id(),
            "threadId": thread_id,
        });
        if let Some(reason) = reason {
            command["reason"] = json!(reason);
        }
        self.dispatch(command, cx);
    }

    /// Sends one command. The page says when the server refused it.
    pub fn dispatch(&self, command: Value, cx: &mut Context<Self>) {
        if self._live.is_none() {
            return;
        }
        live::call(
            cx,
            "orchestration.dispatchCommand",
            command,
            |this, answer, cx| {
                if let Err(error) = answer {
                    this.save_error = Some(error.to_string().into());
                    cx.notify();
                }
            },
        );
    }

    /// Stops one request of a member. Its end is written by the client that ran it, or by the
    /// server when that client is gone; asking again only interrupts the session again.
    pub fn stop_request(&mut self, id: &str, whole_team: bool, cx: &mut Context<Self>) {
        let Some(request) = document::by_id(list(&self.doc, "groupRequests"), id) else {
            return;
        };
        let thread = some_text(request, "threadId").map(str::to_owned);
        if !document::flag(request, "stopRequested") {
            let id = id.to_owned();
            self.edit(move |doc| runs::mark_stopped(doc, &id, whole_team), cx);
        }
        if let Some(thread) = thread {
            self.stop_thread(&thread, None, cx);
        }
    }

    /// Stops every run of a member.
    pub fn stop_member(&mut self, agent_id: &str, cx: &mut Context<Self>) {
        let Some(team) = document::agent(&self.doc, agent_id)
            .and_then(|agent| some_text(agent, "groupId"))
            .and_then(|team| document::group(&self.doc, team))
        else {
            return;
        };
        let ids: Vec<String> = runs::working(&self.doc, team)
            .into_iter()
            .filter(|run| text(run.agent, "id") == agent_id)
            .map(|run| run.request.to_owned())
            .collect();
        for id in ids {
            self.stop_request(&id, false, cx);
        }
    }

    /// Deletes an agent that is in no team, with every thread it leaves.
    pub fn delete_agent(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(agent) = document::agent(&self.doc, id) else {
            return;
        };
        if some_text(agent, "groupId").is_some() || !self.can_edit() {
            return;
        }
        let threads = document::owned_thread_ids(&self.doc, agent, self.threads());
        let agent_id = id.to_owned();
        self.edit(move |doc| edits::remove_agent(doc, &agent_id), cx);
        for thread_id in threads {
            let command = json!({
                "type": "thread.delete",
                "commandId": command_id(),
                "threadId": thread_id,
                "deleteProviderHistory": true,
            });
            self.dispatch(command, cx);
        }
    }
}
