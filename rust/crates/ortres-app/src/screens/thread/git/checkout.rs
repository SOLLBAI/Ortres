//! One checkout of the server: its live Git status and the action that runs in it.
//!
//! The header, the thread details and the worktree list all show the same folder, so they share
//! one [`Checkout`] and with it one subscription (`vcsEnvironment.status`, `vcsActionManager`).

use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

use gpui_kit::component::notification::Notification;
use gpui_kit::*;
use ortres_client::connection::ConnectionStatus;
use serde_json::{Value, json};

use super::rules::{Action, Local, Remote, Status};
use super::strings;
use crate::live::commands::{new_id, notify, notify_failure, now_ms, reason};
use crate::live::{self, Live};

/// `GIT_ACTION_SUCCESS_VISIBLE_MS`
const SUCCESS_TIME: Duration = Duration::from_secs(10);

/// The step that runs now (`GitActionProgressPresentation`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Progress {
    pub label: String,
    pub output: Option<String>,
    pub since_ms: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Success {
    pub title: String,
    pub detail: Option<String>,
}

/// One `git.runStackedAction`.
#[derive(Clone, Debug)]
pub struct Request {
    pub action: Action,
    pub message: Option<String>,
    pub feature_branch: bool,
    /// `None` takes every changed file.
    pub files: Option<Vec<String>>,
    pub thread_id: Option<String>,
    pub project_id: Option<String>,
}

/// Told the name of a branch that the action made for its commit.
pub type OnBranch = Rc<dyn Fn(String, &mut App)>;

pub struct Checkout {
    cwd: String,
    local: Option<Local>,
    remote: Option<Remote>,
    error: Option<String>,
    progress: Option<Progress>,
    initializing: bool,
    success: Option<Success>,
    /// The message of a commit that failed, for the next try.
    pub kept_message: String,
    stream: Option<Task<()>>,
    connected: bool,
    _expiry: Option<Task<()>>,
    _live: Option<Subscription>,
}

#[derive(Default)]
struct Checkouts(HashMap<String, WeakEntity<Checkout>>);

impl Global for Checkouts {}

impl Checkout {
    fn empty(cwd: &str) -> Self {
        Self {
            cwd: cwd.to_owned(),
            local: None,
            remote: None,
            error: None,
            progress: None,
            initializing: false,
            success: None,
            kept_message: String::new(),
            stream: None,
            connected: false,
            _expiry: None,
            _live: None,
        }
    }

    /// The checkout in `cwd`, followed while anything shows it.
    pub fn of(cwd: &str, cx: &mut App) -> Entity<Self> {
        let open = cx.default_global::<Checkouts>();
        open.0.retain(|_, held| held.upgrade().is_some());
        // Two machines can have a folder of the same path.
        let active = Live::get(cx)
            .and_then(Live::data)
            .and_then(|data| data.active_id());
        let key = format!("{}\0{cwd}", active.unwrap_or_default());
        let open = cx.default_global::<Checkouts>();
        if let Some(held) = open.0.get(&key).and_then(WeakEntity::upgrade) {
            return held;
        }
        let checkout = cx.new(|cx| {
            let mut this = Self::empty(cwd);
            this._live = Some(cx.observe_global::<Live>(Self::reconnect));
            this.reconnect(cx);
            this
        });
        cx.default_global::<Checkouts>()
            .0
            .insert(key, checkout.downgrade());
        checkout
    }

    /// A checkout with a recorded status, for pictures and tests.
    pub fn recorded(cwd: &str, status: Status) -> Self {
        Self {
            local: Some(status.local),
            remote: Some(status.remote),
            ..Self::empty(cwd)
        }
    }

    pub fn cwd(&self) -> &str {
        &self.cwd
    }

    pub fn status(&self) -> Option<Status> {
        Some(Status {
            local: self.local.clone()?,
            remote: self.remote.clone().unwrap_or_default(),
        })
    }

    pub fn local(&self) -> Option<&Local> {
        self.local.as_ref()
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn progress(&self) -> Option<&Progress> {
        self.progress.as_ref()
    }

    pub fn success(&self) -> Option<&Success> {
        self.success.as_ref()
    }

    pub fn is_initializing(&self) -> bool {
        self.initializing
    }

    pub fn is_busy(&self) -> bool {
        self.progress.is_some() || self.initializing
    }

    fn reconnect(&mut self, cx: &mut Context<Self>) {
        let connected =
            Live::get(cx).and_then(Live::connection) == Some(ConnectionStatus::Connected);
        let came_back = connected && !self.connected;
        self.connected = connected;
        if came_back {
            self.subscribe(cx);
        }
    }

    fn subscribe(&mut self, cx: &mut Context<Self>) {
        let request = json!({ "cwd": self.cwd });
        self.stream = Some(live::follow(
            cx,
            "subscribeVcsStatus",
            request,
            |this: &mut Self, event, cx| {
                if this.take_in(event) {
                    cx.notify();
                }
            },
            |this, error, cx| {
                // The connection comes back by itself; anything else is worth reading.
                if let Some(error) = error.filter(|_| this.connected) {
                    this.error = Some(reason(&error));
                    cx.notify();
                }
            },
        ));
    }

    /// Reads one `VcsStatusStreamEvent`; false when nothing changed.
    pub(super) fn take_in(&mut self, event: Value) -> bool {
        let read_local = |event: &Value| {
            let local = event.get("local")?;
            serde_json::from_value::<Local>(local.clone()).ok()
        };
        let read_remote = |event: &Value| {
            let remote = event.get("remote").filter(|remote| !remote.is_null())?;
            serde_json::from_value::<Remote>(remote.clone()).ok()
        };
        let (local, remote) = match event.get("_tag").and_then(Value::as_str) {
            Some("snapshot") => (read_local(&event), read_remote(&event)),
            Some("localUpdated") => (read_local(&event), self.remote.clone()),
            Some("remoteUpdated") => (self.local.clone(), read_remote(&event)),
            _ => return false,
        };
        let changed = self.error.is_some() || local != self.local || remote != self.remote;
        self.local = local;
        self.remote = remote;
        self.error = None;
        changed
    }

    /// Edits and commits made in a terminal publish no status, so a menu asks as it opens.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.stream.is_none() || self.error.is_some() {
            self.subscribe(cx);
        }
        let request = json!({ "cwd": self.cwd });
        live::call(cx, "vcs.refreshStatus", request, |_, _, _| {});
    }

    pub fn initialize(&mut self, window: AnyWindowHandle, cx: &mut Context<Self>) {
        self.initializing = true;
        cx.notify();
        let request = json!({ "cwd": self.cwd });
        live::call(cx, "vcs.init", request, move |this, answer, cx| {
            this.initializing = false;
            match answer {
                Ok(_) => this.refresh(cx),
                Err(error) => notify_failure(window, strings::INITIALIZE_FAILED, &error, cx),
            }
            cx.notify();
        });
    }

    fn begin(&mut self, label: &str, cx: &mut Context<Self>) {
        self.success = None;
        self.progress = Some(Progress {
            label: label.to_owned(),
            output: None,
            since_ms: now_ms(),
        });
        cx.notify();
    }

    fn succeed(&mut self, success: Success, cx: &mut Context<Self>) {
        self.progress = None;
        self.success = Some(success);
        self._expiry = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SUCCESS_TIME).await;
            let _ = this.update(cx, |this, cx| {
                this.success = None;
                cx.notify();
            });
        }));
        cx.notify();
    }

    pub fn pull(&mut self, window: AnyWindowHandle, cx: &mut Context<Self>) {
        self.begin(strings::PULLING, cx);
        let request = json!({ "cwd": self.cwd });
        live::call(cx, "vcs.pull", request, move |this, answer, cx| {
            match answer {
                Ok(answer) => this.succeed(pulled(&answer), cx),
                Err(error) => {
                    this.progress = None;
                    notify_failure(window, strings::PULL_FAILED, &error, cx);
                }
            }
            cx.notify();
        });
    }

    /// Runs `request` to its end, also when the page that started it is closed by then.
    pub fn run(
        &mut self,
        request: Request,
        on_branch: OnBranch,
        window: AnyWindowHandle,
        cx: &mut Context<Self>,
    ) {
        self.begin(strings::STARTING, cx);
        let term = self.status().unwrap_or_default().term();
        let message = request.message.clone().unwrap_or_default();
        let payload = payload(&self.cwd, &request);
        let keep_open = cx.entity();
        live::follow(
            cx,
            "git.runStackedAction",
            payload,
            move |this: &mut Self, event, cx| {
                let _ = &keep_open;
                match event.get("kind").and_then(Value::as_str) {
                    Some("action_finished") => {
                        let result = event.get("result").cloned().unwrap_or_default();
                        if let Some(branch) = created_branch(&result) {
                            on_branch(branch.to_owned(), cx);
                        }
                        this.succeed(finished(&result, term), cx);
                    }
                    Some("action_failed") => {
                        let text = event.get("message").and_then(Value::as_str);
                        let note =
                            Notification::error(text.unwrap_or(strings::ACTION_STOPPED).to_owned());
                        this.fail(note, &message, window, cx);
                    }
                    _ => {
                        if let Some(progress) = &mut this.progress {
                            step(progress, &event, now_ms());
                            cx.notify();
                        }
                    }
                }
            },
            move |this, error, cx| {
                // The stream can end in an error of its own after the action said why it failed.
                if this.progress.is_some() {
                    let text = error.map_or(strings::ACTION_STOPPED.to_owned(), |it| reason(&it));
                    let kept = request.message.unwrap_or_default();
                    this.fail(Notification::error(text), &kept, window, cx);
                }
            },
        )
        .detach();
    }

    fn fail(
        &mut self,
        note: Notification,
        message: &str,
        window: AnyWindowHandle,
        cx: &mut Context<Self>,
    ) {
        self.progress = None;
        if self.kept_message.is_empty() {
            message.clone_into(&mut self.kept_message);
        }
        notify(window, note.title(strings::ACTION_FAILED), cx);
        cx.notify();
    }
}

fn payload(cwd: &str, request: &Request) -> Value {
    let mut payload = json!({
        "actionId": new_id(),
        "cwd": cwd,
        "action": request.action.as_str(),
    });
    if let Some(message) = &request.message {
        payload["commitMessage"] = json!(message);
    }
    if request.feature_branch {
        payload["featureBranch"] = json!(true);
    }
    if let Some(files) = &request.files {
        payload["filePaths"] = json!(files);
    }
    if let Some(thread) = &request.thread_id {
        payload["threadId"] = json!(thread);
    }
    if let Some(project) = &request.project_id {
        payload["projectId"] = json!(project);
    }
    payload
}

/// Moves `progress` on by one `GitActionProgressEvent`.
pub(super) fn step(progress: &mut Progress, event: &Value, now_ms: i64) {
    let text = |key: &str| event.get(key).and_then(Value::as_str);
    match text("kind") {
        Some("phase_started") => {
            *progress = Progress {
                label: text("label").unwrap_or(strings::STARTING).to_owned(),
                output: None,
                since_ms: now_ms,
            };
        }
        Some("hook_started") => {
            *progress = Progress {
                label: strings::RUNNING_HOOK
                    .replace("{hook}", text("hookName").unwrap_or_default()),
                output: None,
                since_ms: now_ms,
            };
        }
        Some("hook_output") => {
            let last = text("text")
                .into_iter()
                .flat_map(str::lines)
                .map(str::trim)
                .rfind(|line| !line.is_empty());
            if let Some(line) = last {
                progress.output = Some(line.to_owned());
            }
        }
        _ => {}
    }
}

/// `resolveThreadBranchUpdate`
fn created_branch(result: &Value) -> Option<&str> {
    let branch = result.get("branch")?;
    if branch.get("status")?.as_str()? != "created" {
        return None;
    }
    branch.get("name")?.as_str()
}

fn finished(result: &Value, term: super::rules::Term) -> Success {
    let at = |path: &str| result.pointer(path).and_then(Value::as_str);
    if at("/pr/status") == Some("created") {
        return Success {
            title: term.fill(strings::CREATED_REQUEST),
            detail: None,
        };
    }
    Success {
        title: at("/toast/title").unwrap_or(strings::DONE).to_owned(),
        detail: at("/toast/description").map(str::to_owned),
    }
}

fn pulled(answer: &Value) -> Success {
    let text = |key: &str| answer.get(key).and_then(Value::as_str);
    let branch = text("refName").unwrap_or_default();
    let (title, detail) = match (text("status"), text("upstreamRef")) {
        (Some("pulled"), Some(upstream)) => (
            strings::PULLED,
            strings::PULLED_FROM.replace("{upstream}", upstream),
        ),
        (Some("pulled"), None) => (strings::PULLED, strings::PULLED_FROM_UPSTREAM.to_owned()),
        _ => (
            strings::ALREADY_UP_TO_DATE,
            strings::SYNCHRONIZED.to_owned(),
        ),
    };
    Success {
        title: title.to_owned(),
        detail: Some(detail.replace("{ref}", branch)),
    }
}
