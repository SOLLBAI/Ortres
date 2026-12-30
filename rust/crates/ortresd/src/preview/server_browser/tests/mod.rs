//! `ServerBrowser.test.ts`, each case under its TypeScript title in snake_case.

mod closing;
mod desktop;
mod downloads;
mod fakes;
mod file_pickers;
mod navigation;
mod profiles;
mod real_browser;
mod recording;
mod tab_budget;
mod viewers;

use std::path::Path;

use pretty_assertions::assert_eq;
use serde_json::json;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use super::*;
use crate::device::device_service::test_hosts::in_time;
use crate::mcp::mcp_invocation_context::{
    McpInvocationScope, McpThreadCaller, McpThreadInvocationScope,
};
use crate::mcp::preview_automation_broker::{
    PreviewAutomationError, PreviewAutomationErrorTag as Tag, PreviewAutomationInvokeInput,
    PreviewAutomationOperation as Operation,
};
use crate::preview::manager::{
    PreviewCloseInput, PreviewEvent, PreviewListInput, PreviewNavStatus, PreviewOpenInput,
    PreviewRuntime, PreviewSessionSnapshot,
};
use crate::preview_agent_activity::PreviewAgentActivity;

use crate::preview::reported_profiles::{
    BrowserProfile, BrowserProfileKind, PreviewReportProfilesInput,
};
use fakes::*;

const THREAD: &str = "browser-test-thread";
const ENVIRONMENT: &str = "browser-test-environment";

type Answer = Result<Value, PreviewAutomationError>;

/// The test layer: the real broker, manager and agent activity around the fake browser and desktop.
struct Harness {
    browser: ServerBrowser,
    world: Arc<World>,
    clock: Arc<ManualClock>,
    desktop: Arc<FakeDesktop>,
    operations: Arc<FakeOperations>,
    manager: Arc<PreviewManager>,
    broker: Arc<PreviewAutomationBroker>,
    activity: PreviewAgentActivity,
    turns: mpsc::UnboundedReceiver<(String, bool)>,
    dir: PathBuf,
    /// Removed when the test ends; `None` when the test shares the folder between two servers.
    _owned_dir: Option<tempfile::TempDir>,
}

impl Harness {
    async fn new() -> Self {
        let dir = tempfile::tempdir().expect("a folder");
        let mut harness = Self::start(dir.path(), true).await;
        harness._owned_dir = Some(dir);
        harness
    }

    /// `ready`: a server with one agent tab open.
    async fn ready() -> (Self, String) {
        let harness = Self::new().await;
        let tab_id = harness.open(json!({})).await;
        (harness, tab_id)
    }

    async fn start(dir: &Path, has_desktop: bool) -> Self {
        let world = World::new();
        let clock = Arc::clone(&world.clock);
        let (turn, turns) = mpsc::unbounded_channel();
        let desktop = FakeDesktop::new(Arc::clone(&clock), turn);
        let desktop_channel: Arc<dyn DesktopChannel> = if has_desktop {
            Arc::new(DesktopHandle(Arc::clone(&desktop)))
        } else {
            let channel = crate::preview::desktop_browser_channel::layer(None, None);
            Arc::new(SharedDesktopChannel(Arc::new(channel)))
        };
        let operations = FakeOperations::new(Arc::clone(&world));
        let manager = Arc::new(crate::preview::manager::make());
        let broker = crate::mcp::preview_automation_broker::make::make();
        let activity = crate::preview_agent_activity::make();
        let contexts = Arc::clone(&world);
        let browser = viewer_state::make(ServerBrowserInputs {
            base_dir: dir.to_string_lossy().into_owned(),
            state_dir: dir.join("userdata"),
            attachments_dir: dir.join("userdata/attachments"),
            environment_id: ENVIRONMENT.to_owned(),
            host: HostProcess {
                environment: HashMap::new(),
                platform: "darwin".to_owned(),
                executable_path: "/usr/local/bin/ortres".to_owned(),
                arguments: Vec::new(),
                is_executable: true,
                invoked_as: "ortres".to_owned(),
                working_directory: "/".to_owned(),
                home_directory: "/".to_owned(),
                version: "0.0.0".to_owned(),
            },
            sandbox_blocked: false,
            manager: Arc::clone(&manager),
            broker: Arc::clone(&broker),
            desktop_channel,
            agent_turns: activity.changes(),
            agent_scope: Arc::new(ortres_shared::agent_scope::AgentScope),
            executable: Arc::new(|| {
                async { Err(js_error("mock Chromium does not need an executable")) }.boxed()
            }),
            diagnose: Arc::new(|_| async { None }.boxed()),
            profiles: None,
            contexts: Box::new(move |options| {
                *lock(&contexts.on_context_close) = options.on_context_close;
                Arc::new(FakeContexts(contexts))
            }),
            present_as_chrome: Arc::new(|_| async { Ok(()) }.boxed()),
            page_operations: Arc::clone(&operations) as Arc<dyn ServerBrowserPageOperations>,
            clock: Arc::clone(&clock) as Arc<dyn Clock>,
        })
        .await;
        let harness = Self {
            browser,
            world,
            clock,
            desktop,
            operations,
            manager,
            broker,
            activity,
            turns,
            dir: dir.to_owned(),
            _owned_dir: None,
        };
        until(|| lock(&harness.inner().state).host_connection_id.is_some()).await;
        harness
    }

    fn inner(&self) -> &Arc<Inner> {
        &self.browser.inner
    }

    fn call(&self, operation: Operation, input: Value) -> Call {
        Call {
            broker: Arc::clone(&self.broker),
            session: "agent-a".to_owned(),
            operation,
            input,
            tab_id: None,
            timeout_ms: None,
        }
    }

    /// Opens a new agent tab, with `input` on top of `{ reuseExistingTab: false, show: false }`.
    async fn open(&self, input: Value) -> String {
        self.open_exactly(opening(input)).await
    }

    async fn open_exactly(&self, input: Value) -> String {
        let status = self.call(Operation::Open, input).ok().await;
        status["tabId"].as_str().expect("a tab id").to_owned()
    }

    async fn status(&self, tab_id: &str) -> Value {
        self.call(Operation::Status, json!({}))
            .tab(tab_id)
            .ok()
            .await
    }

    /// `manager.open`: a tab a person opens.
    fn person_opens(&self, url: Option<&str>) -> PreviewSessionSnapshot {
        self.manager_opens(PreviewOpenInput {
            url: url.map(str::to_owned),
            runtime: Some(PreviewRuntime::Server),
            ..blank_open()
        })
    }

    fn manager_opens(&self, input: PreviewOpenInput) -> PreviewSessionSnapshot {
        self.manager.open(input).expect("the tab opens")
    }

    fn sessions(&self) -> Vec<PreviewSessionSnapshot> {
        let input = PreviewListInput {
            thread_id: THREAD.to_owned(),
        };
        self.manager.list(input).sessions
    }

    fn session(&self, tab_id: &str) -> Option<PreviewSessionSnapshot> {
        let mut sessions = self.sessions().into_iter();
        sessions.find(|session| session.tab_id == tab_id)
    }

    fn close_tab(&self, tab_id: &str) -> JoinHandle<()> {
        let manager = Arc::clone(&self.manager);
        let input = PreviewCloseInput {
            thread_id: THREAD.to_owned(),
            tab_id: Some(tab_id.to_owned()),
        };
        tokio::spawn(async move { manager.close(input).await })
    }

    fn tab(&self, tab_id: &str) -> Arc<ServerTab> {
        self.inner().tab(THREAD, tab_id).expect("the server tab")
    }

    async fn attach(&self, tab_id: &str, can_operate: bool) -> ServerBrowserViewer {
        self.browser
            .attach_viewer(viewer_input(tab_id, can_operate))
            .await
            .expect("the viewer attaches")
    }

    /// `openDesktopViewer`: a person's tab on the desktop with one operating viewer.
    async fn open_desktop_viewer(&self) -> DesktopViewer {
        self.desktop.render_next();
        let tab_id = self.person_opens(None).tab_id;
        let viewer = self.attach(&tab_id, true).await;
        let context = self.world.desktop(0).context;
        let cdp = context.session(0);
        DesktopViewer {
            tab_id,
            viewer,
            context,
            cdp,
        }
    }
}

struct DesktopViewer {
    tab_id: String,
    viewer: ServerBrowserViewer,
    context: Arc<FakeContext>,
    cdp: Arc<FakeSession>,
}

impl DesktopViewer {
    fn resize(&self, width: f64, height: f64) {
        *lock(&self.context.css_viewport) = Size { width, height };
        self.cdp.emit("Page.frameResized", json!({}));
    }
}

fn opening(input: Value) -> Value {
    let mut opening = json!({ "reuseExistingTab": false, "show": false });
    for (name, value) in input.as_object().expect("an object") {
        opening[name] = value.clone();
    }
    opening
}

fn blank_open() -> PreviewOpenInput {
    PreviewOpenInput {
        thread_id: THREAD.to_owned(),
        url: None,
        viewport: None,
        profile_id: None,
        runtime: None,
        color_scheme: None,
        zoom_factor: None,
        reveal: None,
        automation_owner: None,
        before_publish: None,
    }
}

fn viewer_input(tab_id: &str, can_operate: bool) -> AttachViewerInput {
    AttachViewerInput {
        thread_id: THREAD.to_owned(),
        tab_id: tab_id.to_owned(),
        can_operate,
        max_width: 1280.0,
        max_height: 800.0,
        quality: 70.0,
    }
}

/// One `broker.invoke`.
struct Call {
    broker: Arc<PreviewAutomationBroker>,
    session: String,
    operation: Operation,
    input: Value,
    tab_id: Option<String>,
    timeout_ms: Option<u64>,
}

impl Call {
    fn tab(mut self, tab_id: &str) -> Self {
        self.tab_id = Some(tab_id.to_owned());
        self
    }

    /// `scope: asSession(session)`.
    fn by(mut self, session: &str) -> Self {
        self.session = session.to_owned();
        self
    }

    fn within(mut self, timeout_ms: u64) -> Self {
        self.timeout_ms = Some(timeout_ms);
        self
    }

    async fn run(self) -> Answer {
        let scope = McpInvocationScope {
            environment_id: ENVIRONMENT.to_owned(),
            capabilities: Default::default(),
            issued_at: 1.0,
            request_namespace: "browser-test".to_owned(),
            thread: None,
            client: None,
            linked_environments: None,
            runtime_mode_ceiling: None,
            workflows: false,
            origin: None,
            forge: None,
        };
        let thread = McpThreadCaller {
            thread_id: THREAD.to_owned(),
            provider_session_id: self.session,
            provider_instance_id: "codex".to_owned(),
            subagent: false,
        };
        self.broker
            .invoke(PreviewAutomationInvokeInput {
                scope: McpThreadInvocationScope {
                    scope: &scope,
                    thread: &thread,
                },
                operation: self.operation,
                input: self.input,
                tab_id: self.tab_id,
                timeout_ms: self.timeout_ms,
                update_current_tab: None,
                on_target_tab: None,
            })
            .await
    }

    async fn ok(self) -> Value {
        self.run().await.expect("the call succeeds")
    }

    /// `Effect.flip`.
    async fn err(self) -> PreviewAutomationError {
        self.run().await.expect_err("the call fails")
    }

    fn fork(self) -> JoinHandle<Answer> {
        tokio::spawn(self.run())
    }
}

/// `vi.waitFor` without its interval: lets the server's tasks run until `condition` holds.
async fn until(mut condition: impl FnMut() -> bool) {
    while !condition() {
        tokio::task::yield_now().await;
    }
}

/// Runs every task that can go on without the test, for a check that nothing happened.
async fn let_tasks_run() {
    for _ in 0..200 {
        tokio::task::yield_now().await;
    }
}

/// A saved profile of a client's report.
fn profile(id: &str, name: &str) -> BrowserProfile {
    BrowserProfile {
        id: id.to_owned(),
        name: name.to_owned(),
        kind: BrowserProfileKind::Persistent,
    }
}

/// Takes outputs until one has `tag`.
async fn next_output(viewer: &ServerBrowserViewer, tag: &str) -> ServerBrowserViewerOutput {
    loop {
        let output = viewer.output.take().await;
        if output.tag() == tag {
            return output;
        }
    }
}

/// `Queue.clear`.
fn drain(viewer: &ServerBrowserViewer) -> Vec<Value> {
    std::iter::from_fn(|| viewer.output.poll())
        .map(|output| shown(&output))
        .collect()
}

fn tags(outputs: &[Value]) -> Vec<&str> {
    let tags = outputs.iter().filter_map(|output| output["_tag"].as_str());
    tags.collect()
}

fn viewport_sizes(outputs: &[Value]) -> Vec<String> {
    outputs
        .iter()
        .filter(|output| output["_tag"] == "viewport")
        .map(|output| format!("{}x{}", output["width"], output["height"]))
        .collect()
}

/// Asserts that `actual` has every field of `expected`, as `toMatchObject` does.
#[track_caller]
fn assert_matches(actual: &Value, expected: &Value) {
    let mut shared = actual.clone();
    if let (Some(fields), Some(expected)) = (shared.as_object_mut(), expected.as_object()) {
        fields.retain(|name, _| expected.contains_key(name));
    }
    assert_eq!(&shared, expected, "{actual}");
}

/// The answer `read` gives for the first event it knows.
async fn event_where<T>(
    events: &mut broadcast::Receiver<PreviewEvent>,
    mut read: impl FnMut(PreviewEvent) -> Option<T>,
) -> T {
    loop {
        let event = events.recv().await.expect("the manager is alive");
        if let Some(found) = read(event) {
            return found;
        }
    }
}

/// The status of the first `navigated` event of the tab that `wanted` accepts.
async fn navigated(
    events: &mut broadcast::Receiver<PreviewEvent>,
    tab_id: &str,
    wanted: impl Fn(&PreviewNavStatus) -> bool,
) -> PreviewNavStatus {
    event_where(events, |event| match event {
        PreviewEvent::Navigated { snapshot, .. }
            if snapshot.tab_id == tab_id && wanted(&snapshot.nav_status) =>
        {
            Some(snapshot.nav_status)
        }
        _ => None,
    })
    .await
}

fn error_json(error: &PreviewAutomationError) -> Value {
    serde_json::to_value(error).expect("an error is JSON")
}

fn timeout_error(message: impl Into<String>) -> Error {
    js_failure("TimeoutError", message)
}
