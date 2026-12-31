//! Tells the user when another thread finishes, fails or needs them (U6): a toast while the
//! window has the focus, a system notification while it does not, as the settings ask.
//! `ThreadNotificationCoordinator.tsx`, for the one server this app shows. The app plays no
//! sound yet.

pub mod rules;
pub mod strings;

use std::collections::HashMap;
use std::time::Duration;

use gpui_kit::component::WindowExt as _;
use gpui_kit::component::button::Button;
use gpui_kit::component::notification::Notification;
use gpui_kit::*;
use ortres_client::store::{ShellState, ShellStatus};
use serde_json::Value;

use self::rules::{Gate, Kind, Seen};
use crate::live::Live;
use crate::live::commands::now_ms;
use crate::screens::agents::workspace::Conversation;
use crate::shell::Shell;
use crate::shell::sidebar::model::{Status, is_listed, subagent_requests};
use crate::teams::{TeamEvent, Teams};
use ortres_shared::team_runtime::runtime::Notice;

/// Members of one team that finish together make one alert.
const TEAM_ALERT_GAP_MS: i64 = 5_000;

pub const SCREEN_ID: &str = "U6";
pub const IMPLEMENTED: bool = true;

/// Notifications lie over whatever page is open, so this address shows the thread page.
pub fn render(shell: &mut Shell, window: &mut Window, cx: &mut Context<Shell>) -> AnyElement {
    crate::screens::thread::page::render(shell, window, cx)
}

/// The toast of one thread, replaced or removed by its tag.
struct ThreadToast;

/// The thread page a notification opens, by its tag.
#[derive(Default)]
struct Shown(HashMap<String, String>);

pub struct Coordinator {
    shell: WeakEntity<Shell>,
    gate: Gate,
    seen: HashMap<String, Seen>,
    /// The rows last read, to skip updates that did not touch them.
    rows: Option<std::sync::Arc<ShellState>>,
    environment_id: String,
    mode: String,
    in_app: bool,
    toasts: Shown,
    /// System notifications that are still up.
    posted: Shown,
    release: Option<Task<()>>,
    /// When each team's last alert was shown.
    team_told: HashMap<String, i64>,
    _subscriptions: Vec<Subscription>,
}

/// The thread a chat page shows.
fn open_thread(path: &str) -> Option<&str> {
    let mut segments = path.split('/').skip(1);
    match (segments.next(), segments.next(), segments.next()) {
        (Some(environment), Some(thread), None) if environment != "draft" => Some(thread),
        _ => None,
    }
}

/// Starts watching for the window of `shell`, which keeps the returned entity.
pub fn start(window: &mut Window, cx: &mut Context<Shell>) -> Entity<Coordinator> {
    let shell = cx.entity();
    let coordinator = cx.new(|cx| Coordinator::new(&shell, window, cx));
    let weak = coordinator.downgrade();
    let handle = window.window_handle();
    cx.on_system_notification_response(move |response, cx| {
        let path = weak
            .read_with(cx, |this, _| {
                this.posted.0.get(response.tag.as_ref()).cloned()
            })
            .ok()
            .flatten();
        if let Some(path) = path {
            cx.activate(true);
            let _ = handle.update(cx, |_, window, _| window.activate_window());
            crate::shell::navigate(path, cx);
        }
    });
    coordinator
}

impl Coordinator {
    fn new(shell: &Entity<Shell>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let live = cx.observe_global_in::<Live>(window, |this, window, cx| {
            this.read(window, cx);
        });
        let moved = cx.observe_in(shell, window, |this, shell, window, cx| {
            let opened = open_thread(shell.read(cx).route().pathname()).map(str::to_owned);
            if let Some(opened) = opened {
                this.close_toast(&opened, window, cx);
            }
        });
        // Coming back to the window clears what piled up while it was away.
        let focused = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.dismiss_posted(cx);
            }
        });
        let teams = Teams::shared(cx);
        let teams = cx.subscribe_in(&teams, window, |this, _, event, window, cx| {
            this.hear_team(event, window, cx);
        });
        let mut this = Self {
            shell: shell.downgrade(),
            gate: Gate::default(),
            seen: HashMap::new(),
            rows: None,
            environment_id: String::new(),
            mode: String::new(),
            in_app: false,
            toasts: Shown::default(),
            posted: Shown::default(),
            release: None,
            team_told: HashMap::new(),
            _subscriptions: vec![live, moved, focused, teams],
        };
        this.read(window, cx);
        this
    }

    fn dismiss_posted(&mut self, cx: &mut Context<Self>) {
        for (tag, _) in self.posted.0.drain() {
            cx.dismiss_system_notification(&tag).detach();
        }
    }

    fn close_toast(&mut self, thread_id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let tag = rules::tag(&self.environment_id, thread_id);
        if self.toasts.0.remove(&tag).is_some() {
            window.remove_notification1::<ThreadToast>(SharedString::from(tag), cx);
        }
    }

    /// Takes the settings and the thread rows as they are now, and tells what is new.
    fn read(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let live = Live::get(cx);
        let preferences = live.map(|live| live.preferences().values());
        let text = |key: &str| preferences.and_then(|values| values.get(key));
        let mode = text("notificationMode")
            .and_then(Value::as_str)
            .unwrap_or("off")
            .to_owned();
        let in_app = text("inAppNotificationsEnabled") == Some(&Value::Bool(true));
        let rows = live.and_then(Live::shell);
        let environment_id = live
            .and_then(Live::server_config)
            .and_then(|config| {
                let id = config.pointer("/environment/environmentId")?.as_str()?;
                Some(id.to_owned())
            })
            .unwrap_or_else(|| "local".to_owned());

        let settings_changed = mode != self.mode || in_app != self.in_app;
        if mode != self.mode {
            self.dismiss_posted(cx);
        }
        self.mode = mode;
        self.in_app = in_app;
        self.environment_id = environment_id;
        let unchanged = matches!((&self.rows, &rows), (Some(a), Some(b))
            if std::sync::Arc::ptr_eq(a, b));
        self.rows = rows.clone();
        if !rules::shows_on_desktop(&self.mode) && !self.in_app {
            // Nothing is watched, so turning it on again starts afresh.
            self.gate = Gate::default();
            self.seen.clear();
            self.release = None;
            for (tag, _) in std::mem::take(&mut self.toasts.0) {
                window.remove_notification1::<ThreadToast>(SharedString::from(tag), cx);
            }
            return;
        }
        if unchanged && !settings_changed {
            return;
        }
        let snapshot = rows
            .as_ref()
            .filter(|rows| rows.status == ShellStatus::Live)
            .and_then(|rows| rows.snapshot.as_ref());
        let Some(snapshot) = snapshot else {
            self.gate.pause();
            self.release = None;
            return;
        };

        let now = now_ms();
        let requests = subagent_requests(&snapshot.threads);
        let mut next = HashMap::new();
        let mut news = Vec::new();
        for thread in snapshot.threads.iter() {
            // Archived threads stay watched, so that one does not count as new when it returns.
            if !is_listed(thread) && thread.str("archivedAt").is_none() {
                continue;
            }
            let id = thread.id();
            let seen = rules::see(thread, requests.get(id).copied(), now);
            if let Some(kind) = self.gate.observe(id, self.seen.get(id), &seen, now) {
                news.push((id.to_owned(), kind));
            }
            next.insert(id.to_owned(), seen);
        }
        self.seen = next;
        let seen = &self.seen;
        self.gate.retain(|id| seen.contains_key(id));
        for (id, kind) in news {
            self.present(&id, kind, window, cx);
        }
        self.wait_for_release(window, cx);
    }

    fn wait_for_release(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(due) = self.gate.next_due() else {
            self.release = None;
            return;
        };
        let wait = Duration::from_millis(u64::try_from(due - now_ms()).unwrap_or_default());
        self.release = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update_in(cx, |this, window, cx| {
                for id in this.gate.take_due(due.max(now_ms())) {
                    this.present(&id, Kind::Completion, window, cx);
                }
                this.wait_for_release(window, cx);
            });
        }));
    }

    fn present(&mut self, id: &str, kind: Kind, window: &mut Window, cx: &mut Context<Self>) {
        let Some(seen) = self.seen.get(id) else {
            return;
        };
        let alert = Alert {
            kind,
            failed: seen.status == Status::Failed,
            title: rules::alert_title(kind, seen.status),
            body: seen.title.clone(),
            tag: rules::tag(&self.environment_id, id),
            path: format!("/{}/{id}", self.environment_id),
            action: strings::OPEN_THREAD,
        };
        let here = self
            .shell
            .upgrade()
            .is_some_and(|shell| open_thread(shell.read(cx).route().pathname()) == Some(id));
        self.show(alert, here, window, cx);
    }

    fn show(&mut self, alert: Alert, here: bool, window: &mut Window, cx: &mut Context<Self>) {
        let focused = window.is_window_active();
        if self.in_app && focused && !here {
            self.toasts.0.insert(alert.tag.clone(), alert.path.clone());
            window.push_notification(toast(alert), cx);
        } else if rules::shows_on_desktop(&self.mode) && !focused {
            self.posted.0.insert(alert.tag.clone(), alert.path);
            cx.show_system_notification(SystemNotification {
                tag: alert.tag.into(),
                title: alert.title.into(),
                body: alert.body.into(),
                actions: Vec::new(),
            });
        }
    }

    /// What the runner of the agent teams says.
    fn hear_team(&mut self, event: &TeamEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            TeamEvent::Told { notice, .. } => match notice {
                Notice::SaveFailed(why) => {
                    let note = Notification::error(why.clone()).title(strings::TEAM_NOT_SAVED);
                    window.push_notification(note, cx);
                }
                Notice::Finished {
                    name,
                    thread_id,
                    group_id,
                } => {
                    self.team_finished(name, thread_id.as_deref(), group_id.as_deref(), window, cx)
                }
                Notice::WorkflowUndone(_) | Notice::Cleared(_) => {}
            },
            TeamEvent::WorktreeKept { agent_name, .. } => {
                let title = strings::KEPT_WORKTREE.replace("{name}", agent_name);
                let note = Notification::error(strings::KEPT_WORKTREE_WHY).title(title);
                window.push_notification(note, cx);
            }
            TeamEvent::Changed { .. } | TeamEvent::Unread { .. } => {}
        }
    }

    /// `presentWorkspaceCompletion`: a member's alert opens its session, a team's its chat.
    fn team_finished(
        &mut self,
        name: &str,
        thread_id: Option<&str>,
        group_id: Option<&str>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let now = now_ms();
        if let Some(team) = group_id {
            let last = self.team_told.insert(team.to_owned(), now);
            if let Some(last) = last.filter(|last| now - last < TEAM_ALERT_GAP_MS) {
                self.team_told.insert(team.to_owned(), last);
                return;
            }
        }
        let (title, action, id, path) = match (thread_id, group_id) {
            (Some(id), _) => (
                strings::AGENT_COMPLETED,
                strings::OPEN_THREAD,
                id,
                format!("/{}/{id}", self.environment_id),
            ),
            (None, Some(id)) => (
                strings::TEAM_COMPLETED,
                strings::OPEN_TEAM,
                id,
                Conversation::Team(id.to_owned()).path(),
            ),
            (None, None) => return,
        };
        let here = self
            .shell
            .upgrade()
            .is_some_and(|shell| shell.read(cx).route().href() == path);
        let alert = Alert {
            kind: Kind::Completion,
            failed: false,
            title,
            body: name.to_owned(),
            tag: rules::tag(&self.environment_id, id),
            path,
            action,
        };
        self.show(alert, here, window, cx);
    }
}

/// One thing worth telling, and where its button leads.
pub struct Alert {
    pub kind: Kind,
    pub failed: bool,
    pub title: &'static str,
    pub body: String,
    pub tag: String,
    pub path: String,
    pub action: &'static str,
}

/// The in-app toast of an alert.
pub fn toast(alert: Alert) -> Notification {
    let Alert {
        kind,
        failed,
        title,
        body,
        tag,
        path,
        action,
    } = alert;
    let note = match kind {
        Kind::Completion => Notification::success(body),
        Kind::Input if failed => Notification::error(body),
        Kind::Input => Notification::warning(body),
    };
    note.id1::<ThreadToast>(SharedString::from(tag))
        .title(title)
        .action(move |_, _, cx| {
            let path = path.clone();
            Button::new("open-thread")
                .label(action)
                .on_click(cx.listener(move |note, _, window, cx| {
                    note.dismiss(window, cx);
                    crate::shell::navigate(path.clone(), cx);
                }))
        })
        .autohide(true)
}
