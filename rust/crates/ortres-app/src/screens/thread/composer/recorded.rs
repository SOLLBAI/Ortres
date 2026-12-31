//! Recorded threads for the tests and the pictures. Nothing here reaches the app itself.

use std::sync::{Arc, Mutex, PoisonError};

use gpui_kit::*;
use ortres_client::connection::{ConnectionStatus, RpcError, RpcStream};
use ortres_client::store::{
    Row, RowVisibility, ShellSnapshot, ShellState, ShellStatus, ThreadProjection, ThreadState,
    ThreadStatus, VisibleRow,
};
use serde_json::{Value, json};

use super::draft::{DraftAttachment, Notice};
use super::state::{BoxId, Composer, Part};
use crate::data::{Data, EnvironmentTransport, LOCAL_ENVIRONMENT, RpcFuture};
use crate::live::Live;
use crate::screens::thread::timeline::recorded::NOW;
use crate::screens::thread::timeline::view::TimelineView;
use crate::theme::Theme;

/// A server that keeps what it is asked and answers `{}`.
pub struct Server {
    config: Arc<Value>,
    calls: Mutex<Vec<(String, Value)>>,
    refused: Mutex<Vec<&'static str>>,
}

impl Server {
    /// Lets the next call to `method` fail.
    pub fn refuse_once(&self, method: &'static str) {
        let mut refused = self.refused.lock().unwrap_or_else(PoisonError::into_inner);
        refused.push(method);
    }

    /// The payloads of the calls to `method` so far.
    pub fn calls(&self, method: &str) -> Vec<Value> {
        let calls = self.calls.lock().unwrap_or_else(PoisonError::into_inner);
        let calls = calls.iter().filter(|(called, _)| called == method);
        calls.map(|(_, payload)| payload.clone()).collect()
    }
}

impl EnvironmentTransport for Server {
    fn status(&self) -> ConnectionStatus {
        ConnectionStatus::Connected
    }
    fn server_config(&self) -> Option<Arc<Value>> {
        Some(Arc::clone(&self.config))
    }
    fn call(&self, method: String, payload: Value) -> RpcFuture<Value> {
        let mut calls = self.calls.lock().unwrap_or_else(PoisonError::into_inner);
        let mut refused = self.refused.lock().unwrap_or_else(PoisonError::into_inner);
        let held = refused.iter().position(|held| *held == method);
        calls.push((method, payload));
        let answer = match held.map(|at| refused.remove(at)) {
            Some(method) => Err(RpcError::Fail(json!({ "message": method }))),
            None => Ok(json!({})),
        };
        Box::pin(async { answer })
    }
    fn subscribe(&self, _: String, _: Value) -> RpcFuture<RpcStream> {
        Box::pin(async { Err(RpcError::Disconnected) })
    }
}

pub fn config() -> Value {
    let effort = json!([{ "id": "effort", "label": "Effort", "type": "select", "options": [
        { "id": "low", "label": "Low" },
        { "id": "medium", "label": "Medium", "isDefault": true },
        { "id": "high", "label": "High" },
    ] }]);
    let model = |slug: &str, name: &str, is_default: bool| {
        json!({ "slug": slug, "name": name, "isDefault": is_default, "isCustom": false,
            "capabilities": { "optionDescriptors": effort } })
    };
    json!({
        "environment": { "environmentId": "env", "capabilities": {
            "freshContext": true, "threadForceStop": true,
            "fileAttachments": { "maxUploadBytes": 52_428_800 },
        } },
        "keybindings": [],
        "settings": {
            "favorites": [{ "provider": "claudeAgent", "model": "sonnet" }],
            "modelUsage": [],
        },
        "providers": [
            { "instanceId": "claudeAgent", "driver": "claudeAgent", "displayName": "Claude",
              "enabled": true, "installed": true, "status": "ready", "version": "2.0.0",
              "auth": { "status": "authenticated" },
              "slashCommands": [
                  { "name": "compact", "description": "Shorten the conversation" },
                  { "name": "review", "description": "Review the changes" },
              ],
              "skills": [],
              "models": [model("opus", "Opus", true), model("sonnet", "Sonnet", false)] },
            { "instanceId": "codex", "driver": "codex", "displayName": "Codex",
              "enabled": true, "installed": true, "status": "error", "version": "1.0.0",
              "auth": { "status": "unauthenticated" }, "slashCommands": [], "skills": [],
              "models": [model("gpt", "GPT", true)] },
        ],
    })
}

/// Makes a recorded server the one the app talks to.
pub fn connect(config: Value, cx: &mut App) -> std::io::Result<Arc<Server>> {
    let server = Arc::new(Server {
        config: Arc::new(config),
        calls: Mutex::default(),
        refused: Mutex::default(),
    });
    let runtime = tokio::runtime::Builder::new_current_thread().build()?;
    let data = Data::new(runtime.handle(), || {});
    data.add_transport(LOCAL_ENVIRONMENT, server.clone(), None);
    cx.set_global(Live::with_data(Arc::new(data)));
    Ok(server)
}

fn rows(value: &Value) -> Arc<Vec<Row>> {
    let rows = value.as_array().into_iter().flatten();
    Arc::new(rows.cloned().map(Row::from).collect())
}

/// A thread with these lists of rows, named as in the projection; those left out are empty.
pub fn projection(lists: &Value) -> ThreadProjection {
    let list = |key: &str| rows(&lists[key]);
    let mut thread = json!({ "id": "t", "projectId": "p", "title": "Fix the sidebar",
        "providerInstanceId": "claudeAgent", "activeProviderThreadId": "pt",
        "runtimeMode": "full-access", "worktreePath": null,
        "modelSelection": { "instanceId": "claudeAgent", "model": "opus" } });
    if let (Some(thread), Some(more)) = (thread.as_object_mut(), lists["thread"].as_object()) {
        thread.extend(more.clone());
    }
    let items = list("turnItems");
    let visible = items.iter().map(|item| VisibleRow {
        visibility: RowVisibility::Local,
        source_thread_id: "t".into(),
        source_item_id: item.id().into(),
        item: item.clone(),
    });
    ThreadProjection {
        thread: Row::from(thread),
        runs: list("runs"),
        attempts: list("attempts"),
        nodes: list("nodes"),
        subagents: list("subagents"),
        provider_sessions: list("providerSessions"),
        provider_threads: list("providerThreads"),
        provider_turns: list("providerTurns"),
        runtime_requests: list("runtimeRequests"),
        messages: list("messages"),
        plans: list("plans"),
        visible_turn_items: Arc::new(visible.collect()),
        turn_items: items,
        checkpoint_scopes: list("checkpointScopes"),
        checkpoints: list("checkpoints"),
        context_handoffs: list("contextHandoffs"),
        context_transfers: list("contextTransfers"),
        updated_at: "".into(),
    }
}

pub fn thread(lists: &Value) -> Arc<ThreadState> {
    Arc::new(ThreadState {
        projection: Some(projection(lists)),
        status: ThreadStatus::Live,
        ..ThreadState::default()
    })
}

pub fn shell(threads: Value) -> Arc<ShellState> {
    let projects = json!([{ "id": "p", "title": "ortres", "workspaceRoot": "/work/ortres" }]);
    Arc::new(ShellState {
        snapshot: Some(ShellSnapshot {
            sequence: 1,
            projects: rows(&projects),
            threads: rows(&threads),
            older_settled: None,
            removals: 0,
        }),
        status: ShellStatus::Live,
        error: None,
    })
}

/// A composer that shows `lists` as thread `t`, or a new thread for `None`.
pub fn composer(lists: Option<&Value>, window: &mut Window, cx: &mut App) -> Entity<Composer> {
    let id = if lists.is_some() { "t" } else { "" };
    let composer = cx.new(|cx| Composer::recorded(id, window, cx));
    composer.update(cx, |composer, cx| {
        let shell = shell(json!([{ "id": "t", "projectId": "p", "title": "Fix the sidebar" }]));
        composer.read(lists.map(thread), Some(shell), window, cx);
        composer.focus(window, cx);
    });
    composer
}

/// Types `text` into the box on screen.
pub fn write(composer: &Entity<Composer>, text: &str, window: &mut Window, cx: &mut App) {
    composer.update(cx, |composer, cx| composer.insert(text, window, cx));
}

pub fn question() -> Value {
    json!({
        "runs": [{ "id": "r", "ordinal": 1, "status": "waiting" }],
        "runtimeRequests": [{ "id": "q", "kind": "user_input", "status": "pending",
            "createdAt": "2026-06-20T00:00:00.000Z", "responseCapability": { "type": "live" } }],
        "turnItems": [{ "id": "i", "type": "user_input_request", "requestId": "q", "questions": [
            { "id": "one", "header": "Storage", "question": "Where should the list be kept?",
              "options": [
                  { "label": "On the server", "description": "Every device sees it" },
                  { "label": "On this computer", "description": "Works without a connection" },
              ] },
            { "id": "two", "header": "Name", "question": "What is it called?", "options": [] },
        ] }],
    })
}

pub fn approval() -> Value {
    json!({
        "runs": [{ "id": "r", "ordinal": 1, "status": "waiting" }],
        "runtimeRequests": [{ "id": "a", "kind": "command", "status": "pending",
            "createdAt": "2026-06-20T00:00:00.000Z",
            "responseCapability": { "type": "live", "supportsFeedback": true } }],
        "turnItems": [{ "id": "i", "type": "approval_request", "requestId": "a",
            "prompt": "cargo update --workspace", "reason": "Needs the network" }],
    })
}

/// A turn in progress, with a goal and two messages behind it.
pub fn working() -> Value {
    let queued = |id: &str, ordinal: u32, message: &str| json!({ "id": id, "ordinal": ordinal, "status": "queued", "userMessageId": message });
    json!({
        "runs": [
            { "id": "r", "ordinal": 1, "status": "running", "startedAt": "2026-06-20T00:00:00.000Z" },
            queued("q1", 2, "m1"),
            queued("q2", 3, "m2"),
        ],
        "messages": [
            { "id": "m1", "text": "Then update the documentation" },
            { "id": "m2", "text": "And run the tests of the sidebar once more" },
        ],
        "providerThreads": [{ "id": "pt", "providerSessionId": "s", "goal": {
            "objective": "Make the sidebar fast", "status": "active", "tokensUsed": 48_200,
            "tokenBudget": 200_000, "timeUsedSeconds": 372, "checks": 2 } }],
    })
}

fn failed() -> Value {
    json!({
        "thread": { "providerInstanceId": "codex",
            "modelSelection": { "instanceId": "codex", "model": "gpt" } },
        "runs": [{ "id": "r", "ordinal": 1, "status": "failed", "rootNodeId": "n",
            "completedAt": "2026-06-20T00:01:00.000Z" }],
        "turnItems": [{ "id": "e", "type": "error", "status": "failed", "runId": "r",
            "nodeId": "n", "ordinal": 1, "updatedAt": "2026-06-20T00:01:00.000Z",
            "failure": { "class": "provider_error", "message": "The provider closed the stream." } }],
    })
}

pub fn setup() -> Value {
    let stage = |id: &str, status: &str, detail: Option<&str>, tail: Value| {
        json!({ "id": id, "status": status, "startedAt": "2026-06-20T00:00:00.000Z",
            "endedAt": "2026-06-20T00:00:04.000Z", "percent": null, "detail": detail,
            "tail": tail })
    };
    json!({
        "threadId": "t", "phase": "done", "startedAt": "2026-06-20T00:00:00.000Z",
        "endedAt": "2026-06-20T00:00:12.000Z", "branch": "fix/sidebar", "baseRef": "main",
        "worktreePath": "/work/ortres-fix", "error": null,
        "setupScript": { "name": "Install", "command": "vp i", "terminalId": "x" },
        "stages": [
            stage("fetch", "done", None, json!([])),
            stage("checkout", "done", Some("4120 files"), json!([])),
            stage("submodules", "skipped", None, json!([])),
            stage("setup-script", "failed", Some("exit 1"), json!(["Resolving", "No network"])),
            stage("agent", "done", None, json!([])),
        ],
    })
}

/// What a picture shows.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Scene {
    NewThread,
    Message,
    Models,
    Working,
    Approval,
    Question,
    Menu,
    Stash,
    Banners,
    Page,
    /// A new thread with its list of projects open.
    Projects,
}

fn draw_setup(composer: &mut Composer, _: &mut Window, cx: &mut Context<Composer>) -> AnyElement {
    let sizes = Theme::installed(cx).sizes;
    let card = composer.setup_card(&setup(), cx);
    div()
        .w_full()
        .px(sizes.workspace_gutter)
        .pb_4()
        .flex()
        .justify_center()
        .child(
            div()
                .w_full()
                .max_w(sizes.chat_content_max_width)
                .child(card),
        )
        .into_any_element()
}

/// A turn that asks to run a command, with two messages queued behind it.
pub fn asking_page() -> Value {
    let mut lists = working();
    let step = |id: &str, kind: &str, more: Value| {
        let mut item = json!({ "id": id, "type": kind, "status": "completed", "runId": "r",
            "updatedAt": "2026-06-20T00:00:05.000Z" });
        if let (Some(item), Some(more)) = (item.as_object_mut(), more.as_object()) {
            item.extend(more.clone());
        }
        item
    };
    lists["turnItems"] = json!([
        step(
            "u",
            "user_message",
            json!({ "createdBy": "user",
            "text": "Update the dependencies of the workspace" })
        ),
        step(
            "m",
            "assistant_message",
            json!({
            "text": "I will look at what is outdated first, then update the lock file." })
        ),
        step(
            "p",
            "proposed_plan",
            json!({
            "markdown": "# Update the workspace\n\n1. List what is outdated\n2. Update the lock file\n3. Run the tests" })
        ),
        step(
            "c",
            "command_execution",
            json!({ "input": "cargo tree --depth 1" })
        ),
        step(
            "i",
            "approval_request",
            json!({ "status": "waiting", "requestId": "a",
            "prompt": "cargo update --workspace", "reason": "Needs the network" })
        ),
    ]);
    lists["runtimeRequests"] = approval()["runtimeRequests"].clone();
    lists
}

struct Page {
    timeline: Option<Entity<TimelineView>>,
    parts: Vec<AnyView>,
}

impl Render for Page {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = Theme::installed(cx).colors;
        div()
            .size_full()
            .flex()
            .flex_col()
            .justify_end()
            .bg(colors.background)
            .text_color(colors.foreground)
            .children(
                self.timeline
                    .clone()
                    .map(|timeline| div().flex_1().min_h_0().w_full().child(timeline)),
            )
            .children(self.parts.iter().cloned())
    }
}

/// The parts of the thread page around the timeline, one above the other.
pub fn scene(scene: Scene, window: &mut Window, cx: &mut App) -> AnyView {
    // Without a server the picture still shows, as not connected.
    let _ = connect(config(), cx);
    let lists = match scene {
        Scene::NewThread | Scene::Projects => None,
        Scene::Working | Scene::Stash => Some(working()),
        Scene::Approval => Some(approval()),
        Scene::Page => Some(asking_page()),
        Scene::Question => Some(question()),
        Scene::Banners => Some(failed()),
        Scene::Message | Scene::Models | Scene::Menu => Some(json!({})),
    };
    let composer = composer(lists.as_ref(), window, cx);
    match scene {
        Scene::Message => {
            write(
                &composer,
                "Compare this log with\nthe one from yesterday",
                window,
                cx,
            );
            composer.update(cx, |composer, cx| {
                let draft = composer.draft(&BoxId::Thread, window, cx);
                draft.attachments.push(DraftAttachment {
                    id: 1,
                    is_image: false,
                    name: "server.log".to_owned(),
                    mime_type: "text/plain".to_owned(),
                    bytes: Arc::new(vec![b'x'; 48_000]),
                    pasted_text: false,
                    preview: None,
                    stored: None,
                });
                draft.notice = Some(Notice::error("Upload failed").detail("Try again."));
            });
        }
        Scene::Models => composer.update(cx, |composer, cx| composer.open_models(window, cx)),
        Scene::Menu => write(&composer, "/", window, cx),
        Scene::Working => {
            write(&composer, "Look at the colours again later", window, cx);
            composer.update(cx, |composer, cx| composer.stash(window, cx));
        }
        Scene::Stash => {
            write(&composer, "Look at the colours again later", window, cx);
            composer.update(cx, |composer, cx| {
                composer.stash(window, cx);
                composer.toggle_popup(super::popup::PopupKind::Stash, None, window, cx);
            });
        }
        Scene::Projects => composer.update(cx, |composer, cx| {
            let search = Some(super::strings::SEARCH_PROJECTS);
            composer.toggle_popup(super::popup::PopupKind::Projects, search, window, cx);
        }),
        _ => {}
    }
    let timeline = lists
        .as_ref()
        .filter(|_| scene == Scene::Page)
        .map(|lists| {
            let state = Arc::unwrap_or_clone(thread(lists));
            let composer = composer.clone();
            cx.new(|cx| {
                let mut view = TimelineView::recorded(state, NOW, cx);
                view.answer_with(composer, cx);
                view
            })
        });
    if matches!(scene, Scene::NewThread | Scene::Page) {
        let new_thread = scene == Scene::NewThread;
        let strip = crate::screens::thread::git::recorded_strip(new_thread, cx);
        composer.update(cx, |composer, _| composer.strip = Some(strip));
    }
    let mut draws: Vec<super::state::Draw> = vec![Composer::draw_banners];
    if scene == Scene::Banners {
        draws.push(draw_setup);
    }
    draws.extend([
        Composer::draw_requests as super::state::Draw,
        Composer::draw_queue,
        Composer::draw_composer,
    ]);
    let parts = draws
        .into_iter()
        .map(|draw| Part::of(composer.clone(), draw, cx));
    let parts = parts.collect();
    cx.new(|_| Page { timeline, parts }).into()
}
