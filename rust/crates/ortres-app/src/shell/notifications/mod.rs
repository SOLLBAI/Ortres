//! Notifications: thread ends and items that need an answer, with the web gate rules.
//! Rules ported from `ThreadNotificationCoordinator.logic.ts` and `.tsx`.
//! Rendering will use `crate::theme` and `crate::ui` once the native app base lands.

pub mod strings;

use serde::{Deserialize, Serialize};
use std::collections::HashMap;

pub const RELEASED_COMPLETION_GRACE_MS: i64 = 5_000;
const VISIBLE_ITEMS: usize = 50;

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Thread {
    pub id: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub attention: Option<String>,
    #[serde(default)]
    pub request_id: Option<String>,
    #[serde(default)]
    pub settled: bool,
    #[serde(default)]
    pub completed_at: Option<i64>,
    #[serde(default)]
    pub background_wake: bool,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub quiet: bool,
    #[serde(default)]
    pub snoozed_at: Option<i64>,
    #[serde(default)]
    pub snoozed_until: Option<i64>,
    #[serde(default)]
    pub hidden: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    #[serde(default)]
    pub notification_mode: String,
    #[serde(default)]
    pub in_app_notifications_enabled: bool,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct NotificationItem {
    pub id: String,
    pub environment_id: String,
    #[serde(default)]
    pub thread_id: Option<String>,
    pub kind: String,
    #[serde(default)]
    pub status: String,
    pub title: String,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub read: bool,
    #[serde(default)]
    pub created_at: i64,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceEvent {
    pub kind: String,
    #[serde(default)]
    pub environment_id: String,
    #[serde(default)]
    pub thread_id: Option<String>,
    #[serde(default)]
    pub agent_id: Option<String>,
    #[serde(default)]
    pub team_id: Option<String>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Fixture {
    pub connection: String,
    #[serde(default)]
    pub can_read: bool,
    pub environment_id: String,
    #[serde(default)]
    pub active_thread_id: Option<String>,
    #[serde(default)]
    pub focused: bool,
    #[serde(default)]
    pub visible: bool,
    #[serde(default)]
    pub permission: String,
    #[serde(default)]
    pub settings: Settings,
    #[serde(default)]
    pub now: i64,
    #[serde(default)]
    pub hidden_threads: Vec<String>,
    #[serde(default)]
    pub live_threads: Vec<String>,
    #[serde(default)]
    pub threads: Vec<Thread>,
    #[serde(default)]
    pub existing: Vec<NotificationItem>,
    #[serde(default)]
    pub workspace_events: Vec<WorkspaceEvent>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotificationKind {
    Input,
    Completion,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Sound {
    Completion,
    Input,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Presentation {
    InAppToast { sound: Option<Sound> },
    Desktop { sound: Option<Sound> },
    Silent { sound: Option<Sound> },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Alert {
    pub environment_id: String,
    pub thread_id: Option<String>,
    pub kind: NotificationKind,
    pub title: String,
    pub body: String,
    pub tag: String,
    pub toast_type: String,
    pub action_label: String,
    pub active: bool,
    pub require_interaction: bool,
    pub presentation: Presentation,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewState {
    Loading,
    Ready,
    Empty,
    Failed(String),
    Disconnected,
    NoPermission,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OpenTarget {
    Thread {
        environment_id: String,
        thread_id: String,
    },
    Agent {
        agent_id: String,
    },
    Team {
        team_id: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gate {
    handled: HashMap<String, i64>,
    releases: HashMap<String, Release>,
    attended: HashMap<String, Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub at: i64,
    pub due: bool,
}

impl Default for Gate {
    fn default() -> Self {
        Self {
            handled: HashMap::new(),
            releases: HashMap::new(),
            attended: HashMap::new(),
        }
    }
}

impl Gate {
    fn skip(&mut self, key: &str, at: Option<i64>) {
        if let Some(at) = at {
            let current = self.handled.get(key).copied().unwrap_or(i64::MIN);
            if at > current {
                self.handled.insert(key.to_owned(), at);
            }
        }
    }

    fn attend(&mut self, key: &str, prior: Option<&Thread>, next: &Thread) -> bool {
        let Some(attention) = &next.attention else {
            self.attended.remove(key);
            return false;
        };
        if next.request_id.is_none() {
            return Some(attention) != prior.and_then(|p| p.attention.as_ref());
        }
        let seen = self.attended.entry(key.to_owned()).or_default();
        if seen.contains(attention) {
            return false;
        }
        seen.push(attention.clone());
        true
    }

    pub fn pause(&mut self) {
        for release in self.releases.values_mut() {
            release.due = false;
        }
    }

    pub fn retain(&mut self, keys: &[String]) {
        self.handled.retain(|key, _| keys.contains(key));
        self.releases.retain(|key, _| keys.contains(key));
        self.attended.retain(|key, _| keys.contains(key));
    }

    pub fn clear(&mut self) {
        self.handled.clear();
        self.releases.clear();
        self.attended.clear();
    }

    /// Returns the notification kind emitted now; background completion wakes are released by due time.
    pub fn observe(
        &mut self,
        key: &str,
        prior: Option<&Thread>,
        next: &Thread,
        archived: bool,
        quiet: bool,
        snoozed: bool,
    ) -> Option<NotificationKind> {
        let silenced = archived || quiet || snoozed;
        if let Some(pending) = self.releases.get_mut(key) {
            if Some(pending.at) == next.completed_at && !silenced {
                pending.due = true;
                return None;
            }
            self.releases.remove(key);
        }
        if prior.is_none() || silenced {
            self.skip(key, next.completed_at);
        }
        let fresh = self.attend(key, prior, next);
        if prior.is_none() || archived {
            return None;
        }
        if fresh {
            return Some(NotificationKind::Input);
        }
        let Some(at) = next.completed_at else {
            return None;
        };
        if !next.settled || at <= self.handled.get(key).copied().unwrap_or(i64::MIN) {
            return None;
        }
        if next.background_wake {
            self.releases
                .insert(key.to_owned(), Release { at, due: true });
            return None;
        }
        self.handled.insert(key.to_owned(), at);
        Some(NotificationKind::Completion)
    }

    pub fn release_due(&mut self, key: &str, now: i64) -> Option<NotificationKind> {
        let release = self.releases.get(key)?;
        if !release.due || now < release.at + RELEASED_COMPLETION_GRACE_MS {
            return None;
        }
        let at = release.at;
        self.releases.remove(key);
        self.handled.insert(key.to_owned(), at);
        Some(NotificationKind::Completion)
    }

    pub fn pending_release(&self, key: &str) -> Option<&Release> {
        self.releases.get(key)
    }
}

pub fn effective_snoozed(thread: &Thread, at: i64) -> bool {
    thread.snoozed_until.is_some_and(|until| until > at)
}

pub fn is_snoozed_for_notification(thread: &Thread, completed_at: Option<i64>, now: i64) -> bool {
    if effective_snoozed(thread, now) {
        return true;
    }
    let Some(completed_at) = completed_at else {
        return false;
    };
    if let Some(snoozed_at) = thread.snoozed_at {
        if completed_at < snoozed_at {
            return false;
        }
    }
    effective_snoozed(thread, completed_at)
}

pub fn has_notification_sound(mode: &str) -> bool {
    matches!(mode, "input" | "all")
}

pub fn has_desktop_notifications(mode: &str) -> bool {
    matches!(mode, "desktop" | "all")
}

pub fn alert_title(kind: &NotificationKind, status: &str) -> &'static str {
    if *kind == NotificationKind::Completion {
        return strings::THREAD_COMPLETED;
    }
    match status {
        "approval" => strings::APPROVAL_NEEDED,
        "limited" => strings::USAGE_LIMIT_REACHED,
        "failed" => strings::THREAD_FAILED,
        "request" => strings::GUEST_REQUEST,
        _ => strings::INPUT_NEEDED,
    }
}

pub fn toast_type(kind: &NotificationKind, status: &str) -> &'static str {
    if *kind == NotificationKind::Completion {
        "success"
    } else if status == "failed" {
        "error"
    } else {
        "warning"
    }
}

pub fn thread_notification_tag(environment_id: &str, thread_id: &str) -> String {
    format!("{environment_id}:{thread_id}")
}

pub fn workspace_target(event: &WorkspaceEvent) -> Option<OpenTarget> {
    if let Some(thread_id) = &event.thread_id {
        return Some(OpenTarget::Thread {
            environment_id: event.environment_id.clone(),
            thread_id: thread_id.clone(),
        });
    }
    if event.kind == "team" {
        return event.team_id.as_ref().map(|team_id| OpenTarget::Team {
            team_id: team_id.clone(),
        });
    }
    if let Some(team_id) = &event.team_id {
        return Some(OpenTarget::Team {
            team_id: team_id.clone(),
        });
    }
    event.agent_id.as_ref().map(|agent_id| OpenTarget::Agent {
        agent_id: agent_id.clone(),
    })
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Callback {
    Open(OpenTarget),
    OpenSettings,
    RequestDesktopPermission,
    MarkRead(String),
    MarkAllRead,
    Dismiss(String),
    ClearAll,
    Retry,
    PlaySound(Sound),
    ShowDesktop(String),
}

pub trait Callbacks {
    fn dispatch(&mut self, callback: Callback);
}

#[derive(Clone, Debug)]
pub struct Screen {
    pub fixture: Fixture,
    pub gate: Gate,
    pub items: Vec<NotificationItem>,
    pub active_alerts: Vec<Alert>,
    pub search: String,
    pub visible_items: usize,
    pub error: Option<String>,
    pub loading: bool,
}

impl Screen {
    pub fn new(fixture: Fixture) -> Self {
        let items = fixture.existing.clone();
        Self {
            fixture,
            gate: Gate::default(),
            items,
            active_alerts: Vec::new(),
            search: String::new(),
            visible_items: VISIBLE_ITEMS,
            error: None,
            loading: false,
        }
    }

    pub fn view_state(&self) -> ViewState {
        if self.fixture.connection == "loading" || self.loading {
            return ViewState::Loading;
        }
        if self.fixture.connection == "disconnected" {
            return ViewState::Disconnected;
        }
        if !self.fixture.can_read {
            return ViewState::NoPermission;
        }
        if self.fixture.connection == "failed" {
            return ViewState::Failed(
                self.error
                    .clone()
                    .unwrap_or_else(|| strings::FAILED.to_owned()),
            );
        }
        if self.items.is_empty() {
            return ViewState::Empty;
        }
        ViewState::Ready
    }

    pub fn unread_count(&self) -> usize {
        self.items.iter().filter(|item| !item.read).count()
    }

    pub fn hidden(&self, thread_id: &str) -> bool {
        self.fixture.hidden_threads.iter().any(|id| id == thread_id)
            || self
                .fixture
                .threads
                .iter()
                .find(|t| t.id == thread_id)
                .is_some_and(|t| t.hidden)
    }

    pub fn is_thread_active(&self, thread_id: &str) -> bool {
        self.fixture.active_thread_id.as_deref() == Some(thread_id)
    }

    pub fn alert_for(&self, thread: &Thread, kind: NotificationKind) -> Alert {
        let mode = self.fixture.settings.notification_mode.as_str();
        let sound = if has_notification_sound(mode) {
            Some(match kind {
                NotificationKind::Completion => Sound::Completion,
                NotificationKind::Input => Sound::Input,
            })
        } else {
            None
        };
        let active = self.is_thread_active(&thread.id);
        let focused = self.fixture.visible && self.fixture.focused;
        let in_app = self.fixture.settings.in_app_notifications_enabled && focused && !active;
        let desktop = !in_app
            && !focused
            && has_desktop_notifications(mode)
            && self.fixture.permission == "granted";
        let presentation = if in_app {
            Presentation::InAppToast { sound }
        } else if desktop {
            Presentation::Desktop { sound }
        } else {
            Presentation::Silent { sound }
        };
        Alert {
            environment_id: self.fixture.environment_id.clone(),
            thread_id: Some(thread.id.clone()),
            title: alert_title(&kind, &thread.status).to_owned(),
            body: thread.title.clone(),
            tag: thread_notification_tag(&self.fixture.environment_id, &thread.id),
            toast_type: toast_type(&kind, &thread.status).to_owned(),
            action_label: strings::OPEN_THREAD.to_owned(),
            active,
            require_interaction: kind == NotificationKind::Completion,
            kind: kind.clone(),
            presentation,
        }
    }

    /// One observation for a thread, applying the notification gate and recording its alert.
    pub fn observe(&mut self, thread_id: &str, next: Thread, callbacks: &mut dyn Callbacks) {
        let prior = self
            .fixture
            .threads
            .iter()
            .find(|t| t.id == thread_id)
            .cloned();
        let hidden = self.hidden(thread_id);
        let snoozed = is_snoozed_for_notification(&next, next.completed_at, self.fixture.now);
        let emitted = self.gate.observe(
            thread_id,
            prior.as_ref(),
            &next,
            next.archived || hidden,
            next.quiet,
            snoozed,
        );
        if let Some(position) = self.fixture.threads.iter().position(|t| t.id == thread_id) {
            self.fixture.threads[position] = next.clone();
        } else {
            self.fixture.threads.push(next.clone());
        }
        if emitted.is_none() || hidden {
            return;
        }
        let kind = emitted.unwrap();
        let alert = self.alert_for(&next, kind.clone());
        if let Presentation::InAppToast { sound: Some(sound) }
        | Presentation::Desktop { sound: Some(sound) }
        | Presentation::Silent { sound: Some(sound) } = &alert.presentation
        {
            callbacks.dispatch(Callback::PlaySound(sound.clone()));
        }
        if matches!(alert.presentation, Presentation::Desktop { .. }) {
            callbacks.dispatch(Callback::ShowDesktop(alert.tag.clone()));
        }
        // Tag replaces an earlier notification from the same thread.
        self.drop_replaced(&alert);
        self.items.insert(
            0,
            NotificationItem {
                id: alert.tag.clone(),
                environment_id: alert.environment_id.clone(),
                thread_id: alert.thread_id.clone(),
                kind: if kind == NotificationKind::Completion {
                    "completion".into()
                } else {
                    "input".into()
                },
                status: next.status.clone(),
                title: alert.title.clone(),
                body: alert.body.clone(),
                read: alert.active,
                created_at: self.fixture.now,
            },
        );
        self.active_alerts.push(alert);
        self.visible_items = VISIBLE_ITEMS;
    }

    fn drop_replaced(&mut self, alert: &Alert) {
        self.items.retain(|item| {
            item.id != alert.tag
                && (item.thread_id != alert.thread_id
                    || item.environment_id != alert.environment_id)
        });
    }

    pub fn release_due(&mut self, thread_id: &str, now: i64, callbacks: &mut dyn Callbacks) {
        let Some(kind) = self.gate.release_due(thread_id, now) else {
            return;
        };
        let Some(thread) = self
            .fixture
            .threads
            .iter()
            .find(|t| t.id == thread_id)
            .cloned()
        else {
            return;
        };
        if self.hidden(thread_id) {
            return;
        }
        let alert = self.alert_for(&thread, kind.clone());
        if let Presentation::InAppToast { sound: Some(sound) }
        | Presentation::Desktop { sound: Some(sound) }
        | Presentation::Silent { sound: Some(sound) } = &alert.presentation
        {
            callbacks.dispatch(Callback::PlaySound(sound.clone()));
        }
        self.drop_replaced(&alert);
        self.items.insert(
            0,
            NotificationItem {
                id: alert.tag.clone(),
                environment_id: alert.environment_id.clone(),
                thread_id: alert.thread_id.clone(),
                kind: "completion".into(),
                status: thread.status.clone(),
                title: alert.title.clone(),
                body: alert.body.clone(),
                read: alert.active,
                created_at: now,
            },
        );
        self.active_alerts.push(alert);
    }

    pub fn present_workspace(&mut self, event: WorkspaceEvent, callbacks: &mut dyn Callbacks) {
        let Some(target) = workspace_target(&event) else {
            return;
        };
        let (title, action) = match &target {
            OpenTarget::Thread { .. } => (strings::THREAD_COMPLETED, strings::OPEN_THREAD),
            OpenTarget::Agent { .. } => (strings::AGENT_COMPLETED, strings::OPEN_AGENT),
            OpenTarget::Team { .. } => (strings::TEAM_COMPLETED, strings::OPEN_TEAM),
        };
        let tag = match &target {
            OpenTarget::Thread {
                environment_id,
                thread_id,
            } => format!("workspace:{environment_id}:thread:{thread_id}"),
            OpenTarget::Agent { agent_id } => format!("workspace:agent:{agent_id}"),
            OpenTarget::Team { team_id } => format!("workspace:team:{team_id}"),
        };
        if self.items.iter().any(|item| item.id == tag) {
            return;
        }
        self.items.insert(
            0,
            NotificationItem {
                id: tag.clone(),
                environment_id: event.environment_id.clone(),
                thread_id: event.thread_id.clone(),
                kind: "completion".into(),
                status: "completed".into(),
                title: format!("{title} · {action}"),
                body: String::new(),
                read: false,
                created_at: self.fixture.now,
            },
        );
        self.active_alerts.push(Alert {
            environment_id: event.environment_id,
            thread_id: event.thread_id,
            kind: NotificationKind::Completion,
            title: title.to_owned(),
            body: String::new(),
            tag,
            toast_type: "success".into(),
            action_label: action.to_owned(),
            active: false,
            require_interaction: true,
            presentation: Presentation::InAppToast { sound: None },
        });
        let _ = callbacks;
    }

    pub fn visible_items(&self) -> Vec<NotificationItem> {
        let needle = self.search.trim().to_lowercase();
        self.items
            .iter()
            .filter(|item| {
                needle.is_empty()
                    || item.title.to_lowercase().contains(&needle)
                    || item.body.to_lowercase().contains(&needle)
            })
            .take(self.visible_items)
            .cloned()
            .collect()
    }

    pub fn grouped(&self) -> [(&'static str, Vec<NotificationItem>); 2] {
        let day_ago = self.fixture.now - 86_400_000;
        let mut today = Vec::new();
        let mut earlier = Vec::new();
        for item in self.visible_items() {
            if item.created_at >= day_ago {
                today.push(item);
            } else {
                earlier.push(item);
            }
        }
        [(strings::TODAY, today), (strings::EARLIER, earlier)]
    }

    pub fn open(&mut self, id: &str, callbacks: &mut dyn Callbacks) {
        let Some(item) = self.items.iter_mut().find(|item| item.id == id) else {
            return;
        };
        item.read = true;
        if let Some(thread_id) = item.thread_id.clone() {
            let environment_id = item.environment_id.clone();
            self.active_alerts.retain(|a| a.tag != id);
            callbacks.dispatch(Callback::Open(OpenTarget::Thread {
                environment_id,
                thread_id,
            }));
        }
    }

    pub fn open_alert(&mut self, tag: &str, callbacks: &mut dyn Callbacks) {
        let Some(alert) = self.active_alerts.iter().find(|a| a.tag == tag).cloned() else {
            return;
        };
        self.active_alerts.retain(|a| a.tag != tag);
        if let Some(thread_id) = alert.thread_id {
            callbacks.dispatch(Callback::Open(OpenTarget::Thread {
                environment_id: alert.environment_id,
                thread_id,
            }));
        }
    }

    pub fn dismiss(&mut self, id: &str) {
        self.items.retain(|item| item.id != id);
        self.active_alerts.retain(|alert| alert.tag != id);
    }

    pub fn dismiss_alert(&mut self, tag: &str) {
        self.active_alerts.retain(|alert| alert.tag != tag);
    }

    pub fn mark_read(&mut self, id: &str, callbacks: &mut dyn Callbacks) {
        if let Some(item) = self.items.iter_mut().find(|item| item.id == id) {
            item.read = true;
            callbacks.dispatch(Callback::MarkRead(id.to_owned()));
        }
    }

    pub fn mark_all_read(&mut self, callbacks: &mut dyn Callbacks) {
        for item in self.items.iter_mut() {
            item.read = true;
        }
        callbacks.dispatch(Callback::MarkAllRead);
    }

    pub fn clear_all(&mut self, callbacks: &mut dyn Callbacks) {
        self.items.clear();
        self.active_alerts.clear();
        callbacks.dispatch(Callback::ClearAll);
    }

    /// Close notifications for hidden/archived threads and for the thread just opened.
    pub fn close_hidden_and_active(&mut self) -> usize {
        let hidden: Vec<String> = self
            .fixture
            .hidden_threads
            .iter()
            .cloned()
            .chain(
                self.fixture
                    .threads
                    .iter()
                    .filter(|t| t.hidden || t.archived)
                    .map(|t| t.id.clone()),
            )
            .collect();
        let active = self.fixture.active_thread_id.clone();
        let closed = |id: &String| hidden.contains(id) || active.as_ref() == Some(id);
        let before = self.items.len();
        self.items
            .retain(|item| !item.thread_id.as_ref().is_some_and(closed));
        self.active_alerts
            .retain(|alert| !alert.thread_id.as_ref().is_some_and(closed));
        before - self.items.len()
    }

    pub fn retain_live(&mut self) {
        if self.fixture.live_threads.is_empty() {
            return;
        }
        self.gate.retain(&self.fixture.live_threads);
        let live = &self.fixture.live_threads;
        self.items
            .retain(|item| item.thread_id.as_ref().map_or(true, |id| live.contains(id)));
    }

    pub fn request_desktop(&mut self, callbacks: &mut dyn Callbacks) {
        callbacks.dispatch(Callback::RequestDesktopPermission);
    }

    pub fn desktop_blocked(&self) -> bool {
        self.fixture.permission == "denied"
    }

    pub fn open_settings(&mut self, callbacks: &mut dyn Callbacks) {
        callbacks.dispatch(Callback::OpenSettings);
    }

    pub fn retry(&mut self, callbacks: &mut dyn Callbacks) {
        self.error = None;
        self.loading = false;
        callbacks.dispatch(Callback::Retry);
    }
}

pub fn load_fixture() -> Fixture {
    serde_json::from_str(include_str!("fixture.json")).expect("valid notifications fixture")
}

/// The screen is written against recorded data. It opens the web app until it reads the server.
pub const SCREEN_ID: &str = "U6";
pub const IMPLEMENTED: bool = false;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    crate::shell::render_placeholder(shell, window, cx)
}

#[cfg(test)]
mod tests;
