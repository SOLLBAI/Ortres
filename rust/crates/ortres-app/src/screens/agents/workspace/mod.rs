//! The team workspace that every page under `/agents` shows and changes.
//!
//! The document itself is in [`Teams`], which also runs the teams: this shows it, and has it read
//! again when a page opens or a thread changes, since the server has no feed for it.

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
pub(super) mod tests;
pub mod workflow;

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::hash::{BuildHasher, Hash, Hasher};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui_kit::*;
use ortres_client::connection::ConnectionStatus;
use ortres_shared::team_runtime::runtime::{Notice, Runtime};
use serde_json::{Value, json};

use self::document::{list, some_text, text};
use crate::data::{DataError, PermissionStatus};
use crate::live::{self, Live};
use crate::teams::{TeamEvent, Teams};

const PROJECT_PREFERENCE: &str = "ortres:agents-workspace-project:v1";
const PROJECT_KEY_PREFIX: &str = "local:";
const OLDER_PAGE: u32 = 40;
const REFRESH: Duration = Duration::from_secs(60);
const THREAD_CHANGE_DELAY: Duration = Duration::from_secs(2);
/// What the manager reads, as the web app words it.
const DESIGN_REQUEST: &str = r#"@{deputy} Please design this team's workflow and write each member's system prompt. Members: {members}. Reply with one Mermaid flowchart in a ```mermaid block: use member names as node labels; draw each link as an arrow with what it means on its label: -->|delegates|, -->|reports to|, -->|then| (waits for), <-->|talks|; add "on success", "on failure" or "on approval" for conditions and "max N" on any loop. For each member add lines like "%% prompt Node: what it owns, how it works, what it hands back". You may add members the work needs."#;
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
    pub(super) chat_markdown: super::chat::message_markdown::Cache,
    projects: Vec<Project>,
    project: Option<Project>,
    phase: Phase,
    /// The document with every edit on it.
    doc: Arc<Value>,
    save_error: Option<SharedString>,
    /// `save_error` says why the document is not on the server.
    save_failed: bool,
    was_saving: bool,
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
    /// `None` for a recorded workspace.
    teams: Option<Entity<Teams>>,
    _follows: Vec<Subscription>,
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
    /// Show the team chat, where the manager was asked to design the workflow.
    OpenChat,
    /// Open the panel on the right, at the rule that has this id.
    EditRule(String),
    CloseOverview,
    OpenTasks,
    OpenTaskCard(u64),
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
    /// Say that something is done, and what it is for.
    Done(String, String),
    /// Offer to stop this team, which cannot move while its members work.
    StopBeforeMove(String),
    /// Say that this team came back under another name, which was taken meanwhile.
    RestoredAs(String, String),
    /// Say that an agent came back under this name, since its own was taken.
    AgentRestoredAs(String),
    /// Open the window that changes this team's name.
    RenameTeam(String),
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

/// Makes `workspace` the one the pages of a test show.
#[cfg(test)]
pub fn share(workspace: &Entity<Workspace>, cx: &mut App) {
    cx.set_global(Shared(workspace.downgrade()));
}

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
            chat_markdown: Default::default(),
            project: None,
            phase: Phase::Disconnected,
            doc: Arc::new(document::empty("")),
            save_error: None,
            save_failed: false,
            was_saving: false,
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
            teams: None,
            _follows: Vec::new(),
            _live: None,
            _timer: None,
        }
    }

    fn live(cx: &mut Context<Self>) -> Self {
        let mut this = Self::bare();
        let teams = Teams::shared(cx);
        this._follows = vec![
            cx.subscribe(&teams, |this, _, event, cx| this.hear(event, cx)),
            cx.observe(&teams, |this, teams, cx| {
                let is_saving = teams.read(cx).has_unsaved(this.project_id());
                let was_saving = std::mem::replace(&mut this.was_saving, is_saving);
                if is_saving {
                    return;
                }
                if this.save_failed {
                    this.save_failed = false;
                    this.save_error = None;
                    cx.notify();
                } else if was_saving {
                    cx.notify();
                }
            }),
        ];
        this.teams = Some(teams);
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
    pub fn is_saving(&self, cx: &App) -> bool {
        self.teams
            .as_ref()
            .is_some_and(|teams| teams.read(cx).has_unsaved(self.project_id()))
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

    #[cfg(test)]
    pub fn disconnect(&mut self, cx: &mut Context<Self>) {
        self.phase = Phase::Disconnected;
        cx.notify();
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

    /// Why the last edit is not on the server; `save_error` can also be about something else.
    pub fn failed_save(&self) -> Option<&SharedString> {
        self.save_error.as_ref().filter(|_| self.save_failed)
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
        self.save_error = None;
        self.save_failed = false;
        self.older.clear();
        self.generation += 1;
        self.read_providers();
        if let (Some(teams), Some(project)) = (&self.teams, &self.project) {
            let (id, root) = (project.id.clone(), project.root.clone());
            teams.update(cx, |teams, cx| teams.open(&id, &root, cx));
        }
        self.show_document(cx);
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
        // Skills and MCP servers may have been installed from the Marketplace meanwhile.
        if self.catalog.was_asked() {
            self.reload_catalog(cx);
        }
    }

    fn read(&mut self, cx: &mut Context<Self>) {
        if let (Some(teams), Some(project)) = (&self.teams, &self.project) {
            let id = project.id.clone();
            teams.update(cx, |teams, cx| teams.read(&id, cx));
        }
    }

    /// Shows the document as the runner of the teams has it now.
    fn show_document(&mut self, cx: &mut Context<Self>) {
        let Some(teams) = &self.teams else {
            return;
        };
        let teams = teams.read(cx);
        if let Some(doc) = teams.document(self.project_id()) {
            self.paged = teams.older(self.project_id()).to_vec();
            self.doc = Arc::new(doc);
            self.phase = Phase::Ready;
            cx.notify();
        }
    }

    fn hear(&mut self, event: &TeamEvent, cx: &mut Context<Self>) {
        let is_shown = event.project_id() == self.project_id();
        match event {
            TeamEvent::Changed { .. } if is_shown => self.show_document(cx),
            TeamEvent::Changed { project_id } => {
                let teams = self.teams.as_ref().map(|teams| teams.read(cx));
                if let Some(doc) = teams.and_then(|teams| teams.document(project_id)) {
                    self.others.insert(project_id.clone(), Arc::new(doc));
                    cx.notify();
                }
            }
            TeamEvent::WorktreeKept { .. } => {}
            _ if !is_shown => {}
            TeamEvent::Told { notice, .. } => {
                match notice {
                    Notice::WorkflowUndone(reason) => self.locked = Some(reason.clone().into()),
                    Notice::SaveFailed(reason) => {
                        self.save_error = Some(reason.clone().into());
                        self.save_failed = true;
                    }
                    Notice::Finished { .. } | Notice::ForUser { .. } | Notice::Cleared(_) => return,
                }
                cx.notify();
            }
            // The document on screen stays; the next read tries again.
            TeamEvent::Unread { .. } if self.phase == Phase::Ready => {}
            TeamEvent::Unread { error, .. } => {
                self.phase = match error {
                    // Saving now would write over a document this app cannot read.
                    None => Phase::Failed(super::strings::UNREADABLE.into()),
                    Some(DataError::NotConnected | DataError::NoActiveEnvironment) => {
                        Phase::Disconnected
                    }
                    Some(
                        DataError::PermissionRequired { .. } | DataError::Authorization { .. },
                    ) => Phase::NoPermission,
                    Some(error) => Phase::Failed(error.to_string().into()),
                };
                cx.notify();
            }
        }
    }

    fn read_others(&mut self, cx: &mut Context<Self>) {
        if self._live.is_none() {
            return;
        }
        let current = self.project_id().to_owned();
        for project in self.projects.clone() {
            let runs = self
                .teams
                .as_ref()
                .is_some_and(|teams| teams.read(cx).runs(&project.id));
            if project.id == current || runs {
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
    pub fn edit(&mut self, edit: impl FnOnce(&mut Value) + 'static, cx: &mut Context<Self>) {
        if !self.can_edit() {
            return;
        }
        if let Some(teams) = &self.teams {
            let id = self.project_id().to_owned();
            teams.update(cx, |teams, cx| teams.edit(&id, edit, cx));
            self.show_document(cx);
        } else {
            edit(Arc::make_mut(&mut self.doc));
            cx.notify();
        }
    }

    /// Lets the teams' rules do something the user asked for.
    fn act(&mut self, act: impl FnOnce(&Runtime, i64), cx: &mut Context<Self>) {
        if !self.can_edit() {
            return;
        }
        if let Some(teams) = &self.teams {
            let id = self.project_id().to_owned();
            teams.update(cx, |teams, cx| teams.act(&id, act, cx));
            self.show_document(cx);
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

    /// Saves without the short wait for more edits.
    pub fn save_now(&mut self, cx: &mut Context<Self>) {
        self.act(Runtime::flush, cx);
    }

    pub fn retry_save(&mut self, cx: &mut Context<Self>) {
        self.save_error = None;
        self.save_failed = false;
        self.save_now(cx);
        cx.notify();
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
        let team = team.to_owned();
        if let (Some(to), Some(_)) = (&to, &self.teams) {
            let to = to.clone();
            self.act(move |teams, now| teams.say(&team, &to, &words, now), cx);
            return;
        }
        let (id, at) = (command_id(), iso_now());
        self.edit(
            move |doc| messages::post(doc, &team, to.as_deref(), &id, &at, &words),
            cx,
        );
    }

    /// Asks the manager in the team's chat to design the workflow. `false` while the team works.
    pub fn ask_for_design(&mut self, team: &str, cx: &mut Context<Self>) -> bool {
        let Some(group) = document::group(&self.doc, team) else {
            return false;
        };
        let Some(manager) = document::manager_id(group)
            .filter(|_| self.can_edit() && lock::lock_reason(&self.doc, team).is_none())
        else {
            return false;
        };
        let members = document::members(&self.doc, team);
        let names: Vec<&str> = members.iter().map(|member| text(member, "name")).collect();
        let name = members.iter().find(|member| text(member, "id") == manager);
        let words = DESIGN_REQUEST
            .replace(
                "{deputy}",
                name.map_or("Manager", |member| text(member, "name")),
            )
            .replace("{members}", &names.join(", "));
        let manager = manager.to_owned();
        self.post(team, Some(manager), words, cx);
        true
    }

    /// Sends the messages that wait in a team's chat now.
    pub fn send_now(&mut self, team: &str, cx: &mut Context<Self>) {
        self.act(|teams, now| teams.send_now(team, now), cx);
    }

    /// Answers a question the manager asked; `None` dismisses it.
    pub fn answer_question(
        &mut self,
        team: &str,
        message: &str,
        answer: Option<&str>,
        cx: &mut Context<Self>,
    ) {
        self.act(
            |teams, now| teams.answer_question(team, message, answer, now),
            cx,
        );
    }

    /// Takes a message back that did not go out yet.
    pub fn unsend(&mut self, team: &str, message: &str, cx: &mut Context<Self>) {
        self.act(|teams, now| teams.unsend(team, message, now), cx);
    }

    /// Lets members go on whose runs were cut off.
    pub fn go_on(&mut self, requests: &[String], cx: &mut Context<Self>) {
        self.act(|teams, now| teams.go_on(requests, now), cx);
    }

    /// Ends runs that were cut off.
    pub fn dismiss(&mut self, requests: &[String], cx: &mut Context<Self>) {
        self.act(
            |teams, now| {
                for request in requests {
                    teams.dismiss(request, now);
                }
            },
            cx,
        );
    }

    /// Runs a member's failed request again.
    pub fn retry(&mut self, request: &str, cx: &mut Context<Self>) {
        self.act(|teams, now| teams.retry(request, now), cx);
    }

    /// The user's own change of a team's queue.
    pub fn change_queue(&mut self, team: &str, change: &queue::Change, cx: &mut Context<Self>) {
        if let Some(op) = queue::op(&self.doc, change) {
            self.act(
                |teams, now| {
                    teams.edit_queue(team, &[op], now);
                },
                cx,
            );
        }
    }

    /// Stops all that a team does now (`stopTeam`).
    pub fn stop_team(&mut self, team: &str, cx: &mut Context<Self>) {
        self.act(|teams, now| teams.stop_team(team, now), cx);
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
        if self.is_saving(cx) || self._live.is_none() {
            done(self, Moved::Failed, cx);
            return;
        }
        let (from, new_home) = (self.project_id().to_owned(), to.to_owned());
        let payload = json!({
            "fromProjectId": self.project_id(),
            "toProjectId": to,
            "groupId": team,
        });
        live::call(
            cx,
            "teamWorkspace.moveTeam",
            payload,
            move |this, answer, cx| {
                let moved = match answer {
                    Ok(answer) if answer["moved"] == true => Moved::Done,
                    Ok(answer) if text(&answer, "reason") == "team-running" => Moved::Running,
                    _ => Moved::Failed,
                };
                if let (Moved::Done, Some(teams)) = (moved, &this.teams) {
                    let root = this.projects.iter().find(|project| project.id == new_home);
                    let root = root.map(|project| project.root.clone()).unwrap_or_default();
                    teams.update(cx, |teams, cx| {
                        teams.read(&from, cx);
                        teams.open(&new_home, &root, cx);
                    });
                }
                done(this, moved, cx);
            },
        );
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
        self.act(|teams, now| teams.complete_task(id, now), cx);
    }

    /// `sendTeamTask`: hands a planned task to its member.
    pub fn send_task(&mut self, id: &str, cx: &mut Context<Self>) {
        self.act(|teams, now| teams.send_task(id, now), cx);
    }

    /// Takes back the deletion of a team (`undoTeam`).
    pub fn restore_team(&mut self, id: &str, cx: &mut Context<Self>) {
        if !self.can_edit() {
            return;
        }
        let renamed = edits::restored_name(&self.doc, id);
        let team = id.to_owned();
        self.edit(move |doc| edits::restore_group(doc, &team), cx);
        if let Some(name) = renamed {
            cx.emit(PageEvent::RestoredAs(id.to_owned(), name));
        }
    }

    /// `returnTeamCard`: takes a card back to To do.
    pub fn take_card_back(&mut self, id: &str, cx: &mut Context<Self>) {
        self.act(|teams, now| teams.return_card(id, now), cx);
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
        self.act(
            |teams, now| {
                for id in &ids {
                    teams.stop(id, now);
                }
            },
            cx,
        );
    }

    /// Deletes an agent and stops its work. It can come back for an hour.
    pub fn delete_agent(&mut self, id: &str, cx: &mut Context<Self>) {
        let Some(agent) = document::agent(&self.doc, id) else {
            return;
        };
        if !edits::can_delete_agent(&self.doc, id) || !self.can_edit() {
            return;
        }
        let (own, of_profile) = document::owned_thread_ids(agent, self.threads());
        let only_one = some_text(agent, "profileId").is_none_or(|profile| {
            let agents = list(&self.doc, "agents").iter();
            agents
                .filter(|other| some_text(other, "profileId") == Some(profile))
                .count()
                == 1
        });
        let of_profile_now = of_profile.iter().filter(|_| only_one);
        let at_work: Vec<String> = own
            .iter()
            .chain(of_profile_now)
            .filter(|id| {
                self.thread(id).is_some_and(|it| {
                    matches!(thread_activity(it), Activity::Running | Activity::NeedsYou)
                })
            })
            .cloned()
            .collect();
        for thread_id in at_work {
            let command = json!({
                "type": "thread.stop",
                "commandId": command_id(),
                "threadId": thread_id,
            });
            self.dispatch(command, cx);
        }
        let agent_id = id.to_owned();
        self.edit(
            move |doc| edits::delete_agent(doc, &agent_id, &own, &of_profile),
            cx,
        );
    }

    /// Takes back the deletion of an agent.
    pub fn restore_agent(&mut self, id: &str, cx: &mut Context<Self>) {
        let (id, renamed) = (id.to_owned(), Rc::new(RefCell::new(None)));
        let told = Rc::clone(&renamed);
        self.edit(
            move |doc| *told.borrow_mut() = edits::restore_agent(doc, &id),
            cx,
        );
        if let Some(name) = renamed.take() {
            cx.emit(PageEvent::AgentRestoredAs(name));
        }
    }

    /// Deletes a deleted agent's chats without waiting for the end of its hour.
    pub fn end_agent_undo(&mut self, id: &str, cx: &mut Context<Self>) {
        let id = id.to_owned();
        self.edit(move |doc| edits::end_agent_undo(doc, &id), cx);
    }
}
