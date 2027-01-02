//! The browser tab: the server browser's picture, its address bar, and the input that goes back
//! (`PreviewView.tsx` and `ServerBrowserSurface.tsx`).

use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui_kit::TestSupportExt as _;
use gpui_kit::assets::IconName as AssetIcon;
use gpui_kit::component::input::{InputEvent, InputState, SelectAll};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::{Icon, IconName};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_client::connection::{
    Controller, HostNeed, PreviewControl, PreviewEvent, PreviewStream, PreviewStreamTarget,
};
use ortres_shared::preview::{resolve_address_bar_input, resolve_search_url_template};
use ortres_shared::preview_viewport::PREVIEW_VIEWPORT_PRESET_DEFINITIONS;
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::super::shared::{
    failure, is_connected, may, menu_button, message, notice, tool_button, toolbar,
};
use super::frame::{Picture, decode};
use super::history::{self, Visit};
use super::keys::DomKey;
use super::model::{self, LocalServer, Nav, Session, Sessions};
use super::open::Opened;
use super::{strings, wire};
use crate::data::{DataError, PREVIEW_OPERATE};
use crate::live::{self, Live};
use crate::screens::thread::page::{PanelTab, ThreadContext, ThreadEvent};
use crate::shell::shortcuts::{self, ModifierState, ShortcutContext};
use crate::theme::Theme;
use crate::ui::input::input_state;
use crate::ui::{
    Button, ButtonSize, ButtonVariant, Empty, EmptyMediaVariant, InputField, InputSize, ListRow,
};

/// How long a connected stream may stay without a picture before the tab says so.
const NO_FRAME_TIMEOUT: Duration = Duration::from_secs(10);
/// A new, larger picture size reconnects the stream, so it waits until resizing settles.
const GROW_AFTER: Duration = Duration::from_millis(300);
const RESIZE_AFTER: Duration = Duration::from_millis(150);
const MULTI_CLICK: Duration = Duration::from_millis(500);
const WHEEL_LINE: f32 = 16.;
const MAX_DOWNLOAD: usize = 256 * 1024 * 1024;
const CONTEXT: &str = "BrowserPage";
const INCOGNITO: &str = "incognito";

/// The way input goes back to a running stream.
pub trait Wire {
    fn send(&self, input: &Value);
    fn ack(&self);
}

impl Wire for PreviewStream {
    fn send(&self, input: &Value) {
        PreviewStream::send(self, input);
    }

    fn ack(&self) {
        PreviewStream::ack(self);
    }
}

pub type Stream = (Box<dyn Wire>, mpsc::UnboundedReceiver<PreviewEvent>);

/// Opens a stream; `None` without a server.
pub type Connect = Box<dyn Fn(PreviewStreamTarget, &App) -> Option<Stream>>;

fn connect_live(target: PreviewStreamTarget, cx: &App) -> Option<Stream> {
    let (session, runtime) = wire::server(cx)?;
    let (stream, events) = PreviewStream::start(session.http().clone(), target, &runtime);
    Some((Box::new(stream), events))
}

struct Running {
    target: PreviewStreamTarget,
    wire: Box<dyn Wire>,
    _events: Task<()>,
}

/// Why the stream stays ended until it is started again.
enum Ended {
    HostSetup { need: HostNeed, command: String },
    Refused,
}

/// What the running stream has said.
#[derive(Default)]
struct Page {
    picture: Picture,
    viewport: Option<(f64, f64)>,
    control: Option<PreviewControl>,
    pointer: Option<(f64, f64)>,
    chooser: Option<(String, bool)>,
    stalled: bool,
    ended: Option<Ended>,
}

#[derive(Default)]
struct Pointer {
    /// The buttons that are down, `MouseEvent.buttons`.
    buttons: u8,
    clicks: usize,
    moved: Option<Value>,
    wheel: Option<Value>,
    flushing: bool,
    last_click: Option<(MouseButton, std::time::Instant, Point<Pixels>)>,
}

struct KeysBound;

/// The pages of the thread or what they are called may have changed.
pub struct PagesChanged;

impl EventEmitter<PagesChanged> for BrowserView {}

/// A file a page gave, until it is saved or dismissed.
#[derive(Clone)]
pub(super) struct Download {
    pub tab_id: String,
    pub id: String,
    pub file_name: String,
}

impl Global for KeysBound {}

pub struct BrowserView {
    thread_id: String,
    shown: bool,
    /// The page of the panel's tab in front; without one, the latest.
    front: Option<String>,
    /// A page to bring forward once the server has told of it.
    wanted: Option<String>,
    /// The closed pages, as `preview.open` takes them.
    closed: Vec<(String, Value)>,
    /// They outlive the page's tab, as the web's notices do.
    pub(super) downloads: Vec<Download>,
    /// Shows a recorded state and asks no server.
    pub(super) recorded: bool,
    pub(in crate::screens::thread::panel) sessions: Sessions,
    pub(super) servers: Vec<LocalServer>,
    /// The addresses of the project's scripts that the servers were last asked for.
    server_urls: Vec<String>,
    /// The project's visits, the newest first.
    pub(super) visits: Vec<Visit>,
    events: Option<Task<()>>,
    /// Whether the sessions were asked for since the tab was last looked at.
    listed: bool,
    /// Where the panel is asked to show this tab.
    pub(super) context: Option<WeakEntity<ThreadContext>>,
    server_events: Option<Task<()>>,
    connect: Connect,
    running: Option<Running>,
    page: Page,
    /// The largest size of picture asked for so far, in device pixels.
    pub(super) size: Option<(u32, u32)>,
    stage: Bounds<Pixels>,
    pointer: Pointer,
    address: Entity<InputState>,
    address_url: String,
    prompt: Entity<InputState>,
    /// The page's box that this viewer can answer: its words and the answer it starts with.
    asked: Option<(String, String)>,
    /// Holds the keyboard while the box is open: all of it, and its main button.
    dialog_focus: FocusHandle,
    accept_focus: FocusHandle,
    /// What had the keyboard when the box opened, to give it back.
    returns: Option<FocusHandle>,
    /// The keys whose press went to the page, so that only their release follows.
    pressed: Vec<String>,
    /// Text an input method is still composing, shown over the page until a commit replaces it.
    pub(super) composing: Option<String>,
    caret: Point<Pixels>,
    width: Entity<InputState>,
    height: Entity<InputState>,
    toolbar_size: Option<(u32, u32)>,
    details: bool,
    error: Option<(&'static str, String)>,
    focus: FocusHandle,
    stall: Option<Task<()>>,
    grow: Option<Task<()>>,
    resize: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

/// Whether the server draws browser pages itself.
pub(super) fn server_browser(cx: &App) -> bool {
    Live::get(cx)
        .and_then(Live::server_config)
        .and_then(|config| {
            config
                .pointer("/environment/capabilities/serverBrowser")?
                .as_bool()
        })
        .unwrap_or(false)
}

/// `preview.open` of `url` with the Browser settings' choices.
pub fn open_payload(thread_id: &str, url: &str, cx: &App) -> Value {
    let values = Live::get(cx).map(|live| live.preferences().values());
    let value = |key: &str, default: Value| {
        values
            .and_then(|values| values.get(key).cloned())
            .unwrap_or(default)
    };
    json!({
        "threadId": thread_id,
        "url": url,
        "viewport": value("browserDefaultViewport", json!({ "_tag": "fill" })),
        "profileId": value("browserDefaultProfileId", json!("default")),
        "runtime": "server",
        "zoomFactor": value("browserDefaultZoomFactor", json!(1)),
        "colorScheme": value("browserDefaultAppearance", json!("system")),
    })
}

/// Whether new pages take the profile that keeps nothing.
fn opens_incognito(cx: &App) -> bool {
    Live::get(cx).is_some_and(|live| {
        live.preferences().values()["browserDefaultProfileId"].as_str() == Some(INCOGNITO)
    })
}

/// Puts a page that was opened from outside the tab into the project's visits.
pub(super) fn record_visit(thread_id: &str, url: &str, cx: &mut App) {
    if opens_incognito(cx) {
        return;
    }
    let (Some(project), _) = project(thread_id, cx) else {
        return;
    };
    let stored = Live::get(cx).map(|live| live.preferences().values());
    let stored = stored.and_then(|values| values.get(history::PREFERENCE));
    let mut visits = history::read(stored, &project);
    history::record(&mut visits, url, now_ms());
    let value = history::write(stored, &project, &visits);
    // Only the next start would miss it.
    let _ = live::save_preferences(cx, &[(history::PREFERENCE, value)]);
}

/// The thread's project and the addresses its scripts name.
pub(super) fn project(thread_id: &str, cx: &App) -> (Option<String>, Vec<String>) {
    let found = Live::get(cx).and_then(Live::shell).and_then(|shell| {
        let snapshot = shell.snapshot.as_ref()?;
        let thread = snapshot.threads.iter().find(|row| row.id() == thread_id)?;
        let id = thread.str("projectId")?;
        let row = snapshot.projects.iter().find(|row| row.id() == id)?;
        let scripts = row.value().get("scripts").and_then(Value::as_array);
        let urls = scripts
            .into_iter()
            .flatten()
            .filter_map(|script| script.get("previewUrl")?.as_str());
        Some((id.to_owned(), model::bounded_urls(urls)))
    });
    match found {
        Some((id, urls)) => (Some(id), urls),
        None => (None, Vec::new()),
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_millis() as i64)
}

impl BrowserView {
    pub fn new(thread_id: String, window: &mut Window, cx: &mut Context<Self>) -> Self {
        if !cx.has_global::<KeysBound>() {
            cx.set_global(KeysBound);
            // These keys belong to the page while it has the focus.
            cx.bind_keys(
                ["tab", "shift-tab", "ctrl-c", "cmd-c"]
                    .map(|keys| KeyBinding::new(keys, NoAction {}, Some(CONTEXT))),
            );
        }
        let address = input_state(window, cx, strings::ADDRESS);
        let prompt = input_state(window, cx, "");
        let width = input_state(window, cx, "");
        let height = input_state(window, cx, "");
        let mut subscriptions = vec![
            cx.observe_global::<Live>(|this, cx| this.sync(cx)),
            // A link of this thread opened a page in this tab.
            cx.observe_global::<Opened>(|this, cx| {
                let opened = cx.global::<Opened>();
                if opened.thread == this.thread_id {
                    let page = opened.page.clone();
                    this.take_opened(&page, cx);
                }
            }),
            cx.subscribe_in(
                &address,
                window,
                |this, address, event, window, cx| match event {
                    InputEvent::PressEnter { .. } => {
                        let text = address.read(cx).value().to_string();
                        window.focus(&this.focus, cx);
                        this.submit(&text, cx);
                    }
                    InputEvent::Focus => window.dispatch_action(Box::new(SelectAll), cx),
                    _ => {}
                },
            ),
        ];
        subscriptions.push(cx.subscribe(&prompt, |this, _, event, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.answer_dialog(true, cx);
            }
        }));
        for input in [&width, &height] {
            subscriptions.push(cx.subscribe(input, |this, _, event, cx| {
                if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                    this.apply_size(cx);
                }
            }));
        }
        cx.on_release(|this, cx| this.page.picture.clear(cx))
            .detach();
        let mut view = Self {
            thread_id,
            shown: false,
            front: None,
            wanted: None,
            closed: Vec::new(),
            downloads: Vec::new(),
            recorded: false,
            sessions: Sessions::default(),
            servers: Vec::new(),
            server_urls: Vec::new(),
            visits: Vec::new(),
            events: None,
            listed: false,
            context: None,
            server_events: None,
            connect: Box::new(connect_live),
            running: None,
            page: Page::default(),
            size: None,
            stage: Bounds::default(),
            pointer: Pointer::default(),
            address,
            address_url: String::new(),
            prompt,
            asked: None,
            dialog_focus: cx.focus_handle(),
            accept_focus: cx.focus_handle(),
            returns: None,
            pressed: Vec::new(),
            composing: None,
            caret: point(px(0.), px(0.)),
            width,
            height,
            toolbar_size: None,
            details: false,
            error: None,
            focus: cx.focus_handle(),
            stall: None,
            grow: None,
            resize: None,
            _subscriptions: subscriptions,
        };
        view.sync(cx);
        view
    }

    #[cfg(any(test, feature = "shots"))]
    pub(super) fn set_connect(&mut self, connect: Connect) {
        self.connect = connect;
    }

    /// Whether the tab is the one that is looked at; hiding it ends the stream.
    pub fn set_shown(&mut self, shown: bool, cx: &mut Context<Self>) {
        if self.shown == shown {
            return;
        }
        self.shown = shown;
        self.listed &= shown;
        self.sync(cx);
        cx.notify();
    }

    /// Shows the page whose tab is in front. The one before it gets no more frames.
    pub fn select(&mut self, tab_id: &str, cx: &mut Context<Self>) {
        if self.front.as_deref() == Some(tab_id) {
            return;
        }
        self.front = Some(tab_id.to_owned());
        self.running = None;
        self.reset_page();
        self.page.ended = None;
        self.page.viewport = None;
        self.page.picture.clear(cx);
        self.details = false;
        self.address_url = String::from("\0");
        self.sync(cx);
    }

    /// What the tab of a page is called; `None` leaves it the browser's name.
    pub fn page_title(&self, tab_id: &str) -> Option<&str> {
        let label = self.sessions.get(tab_id)?.label();
        (!label.is_empty()).then_some(label)
    }

    /// The page the tab shows.
    fn current(&self) -> Option<&Session> {
        match &self.front {
            Some(tab_id) => self.sessions.get(tab_id),
            None => self.sessions.active(),
        }
    }

    #[cfg(test)]
    pub(super) fn frame_size(&self) -> Option<(f32, f32)> {
        self.page.picture.size()
    }

    /// Closes a page on the server, as its panel tab goes.
    pub fn close_page(&mut self, tab_id: &str, cx: &mut Context<Self>) {
        if !self.is_allowed(cx) {
            return;
        }
        if let Some(session) = self.sessions.get(tab_id).filter(|it| it.on_server) {
            let mut again = json!({
                "threadId": self.thread_id,
                "viewport": session.viewport,
                "profileId": session.profile_id,
                "runtime": "server",
                "zoomFactor": session.zoom,
                "colorScheme": session.color_scheme,
            });
            if session.nav != Nav::Idle {
                again["url"] = session.nav.url().into();
            }
            self.closed.push((tab_id.to_owned(), again));
        }
        self.sessions.remove(tab_id);
        let payload = json!({ "threadId": self.thread_id, "tabId": tab_id });
        live::call(cx, "preview.close", payload, |this, result, cx| {
            // The page is still there: list it, so that its tab comes back.
            if let Err(error) = result {
                this.error = Some((strings::CHANGE_FAILED, failure(&error)));
                this.list(cx);
            }
        });
    }

    /// Whether this viewer may have a new page here.
    pub fn can_open(&self, cx: &App) -> bool {
        (self.recorded || is_connected(cx)) && self.has_server_browser(cx) && self.is_allowed(cx)
    }

    /// A new, empty page in a tab of its own.
    pub fn new_page(&mut self, cx: &mut Context<Self>) {
        let mut payload = open_payload(&self.thread_id, "", cx);
        if let Some(fields) = payload.as_object_mut() {
            fields.remove("url");
        }
        self.open(payload, cx);
    }

    /// Opens a closed page again, at the address it had.
    pub fn reopen(&mut self, tab_id: &str, cx: &mut Context<Self>) {
        match self.closed.iter().position(|(held, _)| held == tab_id) {
            Some(index) => {
                let (_, payload) = self.closed.remove(index);
                self.open(payload, cx);
            }
            None => self.new_page(cx),
        }
    }

    fn open(&mut self, payload: Value, cx: &mut Context<Self>) {
        live::call(cx, "preview.open", payload, |this, result, cx| {
            match result {
                Ok(page) => this.take_opened(&page, cx),
                Err(error) => this.error = Some((strings::OPEN_FAILED, failure(&error))),
            }
            this.sync(cx);
        });
    }

    /// Takes a page that was just opened and brings its tab forward.
    fn take_opened(&mut self, page: &Value, cx: &mut Context<Self>) {
        self.sessions.put(page);
        match Session::read(page) {
            Some(session) => {
                self.wanted = Some(session.tab_id);
                self.show_wanted(cx);
            }
            None => self.reveal(PanelTab::Browser, cx),
        }
        self.sync(cx);
    }

    fn show_wanted(&mut self, cx: &mut Context<Self>) {
        let known = |id: &String| self.sessions.get(id).is_some();
        if let Some(id) = self.wanted.take_if(|id| known(id)) {
            self.reveal(PanelTab::Page { id }, cx);
        }
    }

    fn tab_id(&self) -> Option<String> {
        self.current().map(|session| session.tab_id.clone())
    }

    fn has_server_browser(&self, cx: &App) -> bool {
        self.recorded || server_browser(cx)
    }

    fn is_allowed(&self, cx: &App) -> bool {
        self.recorded || may(PREVIEW_OPERATE, cx)
    }

    /// Starts and ends the streams so that they match what is looked at.
    pub(super) fn sync(&mut self, cx: &mut Context<Self>) {
        let connected = self.recorded || is_connected(cx);
        if !self.recorded {
            if !connected {
                self.events = None;
            } else if self.events.is_none() && self.has_server_browser(cx) && self.is_allowed(cx) {
                // Followed also while hidden: a page that an agent opens brings the panel up.
                self.events = wire::follow(
                    "subscribePreviewEvents",
                    json!({}),
                    |this: &mut Self, event, cx| this.take_event(&event, cx),
                    cx,
                );
                self.listed = false;
            }
            // Asked also while hidden: every page has a tab in the panel.
            if connected && !self.listed && self.events.is_some() {
                self.listed = true;
                self.list(cx);
            }
        }
        cx.emit(PagesChanged);
        if !self.shown {
            self.server_events = None;
            self.stop(cx);
            self.page.picture.clear(cx);
            return;
        }
        if !self.recorded {
            if !connected {
                self.server_events = None;
                cx.notify();
                return;
            }
            let empty = self
                .current()
                .is_none_or(|session| session.nav == Nav::Idle);
            let (project, urls) = project(&self.thread_id, cx);
            if let Some(project) = project {
                self.read_history(&project, cx);
            }
            if !empty {
                self.server_events = None;
            } else if self.server_events.is_none() || urls != self.server_urls {
                self.server_urls = urls;
                let payload = if self.server_urls.is_empty() {
                    json!({})
                } else {
                    json!({ "configuredUrls": self.server_urls })
                };
                self.server_events = wire::follow(
                    "subscribeDiscoveredLocalServers",
                    payload,
                    |this: &mut Self, list, cx| {
                        this.servers = model::local_servers(&list, &this.server_urls);
                        cx.notify();
                    },
                    cx,
                );
            }
        }
        self.sync_stream(cx);
        cx.notify();
    }

    pub(super) fn take_event(&mut self, event: &Value, cx: &mut Context<Self>) {
        let revealed = self
            .sessions
            .reveals(event, &self.thread_id)
            .then(|| event["snapshot"]["tabId"].as_str().map(str::to_owned))
            .flatten();
        self.sessions.apply(event, &self.thread_id);
        if self.shown {
            self.name_visit(cx);
        } else if let Some(id) = revealed {
            self.wanted = Some(id);
        }
        self.show_wanted(cx);
        self.sync(cx);
    }

    /// Asks the panel to bring this tab to the front.
    fn reveal(&mut self, tab: PanelTab, cx: &mut Context<Self>) {
        if let Some(context) = &self.context {
            let _ = context.update(cx, |_, cx| {
                cx.emit(ThreadEvent::OpenPanel(tab));
            });
        }
    }

    fn list(&mut self, cx: &mut Context<Self>) {
        let payload = json!({ "threadId": self.thread_id });
        live::call(cx, "preview.list", payload, |this, result, cx| {
            match result {
                Ok(result) => this.sessions.list(&result),
                Err(error) => this.error = Some((strings::OPEN_FAILED, failure(&error))),
            }
            this.sync(cx);
        });
    }

    /// The stream that should run now.
    fn target(&self) -> Option<PreviewStreamTarget> {
        let session = self.current().filter(|session| session.on_server)?;
        let (max_width, max_height) = self.size?;
        Some(PreviewStreamTarget {
            thread_id: self.thread_id.clone(),
            tab_id: session.tab_id.clone(),
            max_width,
            max_height,
        })
    }

    fn sync_stream(&mut self, cx: &mut Context<Self>) {
        let target = self.target();
        match (&self.running, target) {
            (Some(running), Some(target)) if running.target.tab_id == target.tab_id => {}
            (_, Some(target)) if self.page.ended.is_none() => self.start(target, cx),
            (_, Some(_)) => {}
            (_, None) => self.stop(cx),
        }
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        self.running = None;
        self.stall = None;
        self.grow = None;
        self.resize = None;
        self.reset_page();
        if self.current().is_none() {
            self.page.picture.clear(cx);
        }
    }

    /// Forgets what the last connection said. The picture stays until a new one comes.
    fn reset_page(&mut self) {
        self.page.control = None;
        self.page.chooser = None;
        self.page.pointer = None;
        self.page.stalled = false;
        self.pointer = Pointer::default();
        self.pressed.clear();
        self.stall = None;
    }

    fn start(&mut self, target: PreviewStreamTarget, cx: &mut Context<Self>) {
        if self
            .running
            .as_ref()
            .is_some_and(|running| running.target.tab_id != target.tab_id)
        {
            self.page.picture.clear(cx);
        }
        self.running = None;
        self.reset_page();
        let Some((wire, mut events)) = (self.connect)(target.clone(), cx) else {
            return;
        };
        let task = cx.spawn(async move |this, cx| {
            while let Some(event) = events.recv().await {
                let applied = match event {
                    PreviewEvent::Frame(bytes) => {
                        let Ok(renderer) = this.update(cx, |_, cx| cx.svg_renderer()) else {
                            break;
                        };
                        let image = cx
                            .background_executor()
                            .spawn(async move { decode(bytes, renderer) })
                            .await;
                        this.update(cx, |this, cx| this.frame(image, cx))
                    }
                    event => this.update(cx, |this, cx| this.apply(event, cx)),
                };
                if applied.is_err() {
                    break;
                }
            }
        });
        self.running = Some(Running {
            target,
            wire,
            _events: task,
        });
    }

    /// Shows a decoded frame and asks for the next one.
    fn frame(&mut self, image: Option<Arc<RenderImage>>, cx: &mut Context<Self>) {
        if let Some(image) = image {
            self.page.picture.replace(image, cx);
            self.page.stalled = false;
            self.stall = None;
            cx.notify();
        }
        if let Some(running) = &self.running {
            running.wire.ack();
        }
    }

    pub(super) fn apply(&mut self, event: PreviewEvent, cx: &mut Context<Self>) {
        match event {
            PreviewEvent::Connecting => self.reset_page(),
            PreviewEvent::Connected => {
                if self.page.picture.image().is_none() {
                    self.stall = Some(cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(NO_FRAME_TIMEOUT).await;
                        let _ = this.update(cx, |this, cx| {
                            this.page.stalled = true;
                            cx.notify();
                        });
                    }));
                }
            }
            PreviewEvent::Frame(_) => {}
            PreviewEvent::Viewport { width, height } => self.page.viewport = Some((width, height)),
            PreviewEvent::Control(control) => {
                let had = self.has_control();
                self.page.control = Some(control);
                if !self.has_control() {
                    self.pointer = Pointer::default();
                } else if !had {
                    self.send_size();
                }
            }
            PreviewEvent::Pointer { x, y } => self.page.pointer = Some((x, y)),
            PreviewEvent::Clipboard(text) => {
                cx.write_to_clipboard(ClipboardItem::new_string(text));
            }
            PreviewEvent::Download { id, file_name } => {
                if let Some(tab_id) = self.tab_id() {
                    self.downloads.retain(|held| held.id != id);
                    self.downloads.push(Download {
                        tab_id,
                        id,
                        file_name,
                    });
                }
            }
            PreviewEvent::FileChooser { id, multiple } => {
                self.page.chooser = Some((id, multiple));
            }
            PreviewEvent::FileChooserClosed(id) => {
                if self.page.chooser.as_ref().is_some_and(|held| held.0 == id) {
                    self.page.chooser = None;
                }
            }
            PreviewEvent::Popup(tab_id) => {
                self.sessions.show(&tab_id);
                self.wanted = Some(tab_id);
                self.show_wanted(cx);
                self.sync(cx);
            }
            PreviewEvent::HostSetup { need, command } => {
                self.stop(cx);
                self.page.ended = Some(Ended::HostSetup { need, command });
            }
            PreviewEvent::Refused => {
                self.stop(cx);
                self.page.ended = Some(Ended::Refused);
            }
            PreviewEvent::Gone => {
                if let Some(tab_id) = self.running.as_ref().map(|it| it.target.tab_id.clone()) {
                    self.sessions.remove(&tab_id);
                }
                self.running = None;
                self.sync(cx);
            }
        }
        cx.notify();
    }

    fn restart(&mut self, cx: &mut Context<Self>) {
        self.page.ended = None;
        self.running = None;
        self.sync(cx);
    }

    fn has_control(&self) -> bool {
        self.page
            .control
            .as_ref()
            .is_some_and(|control| control.can_operate && control.controller == Controller::You)
    }

    /// Sends input the server would take from this viewer.
    fn send(&self, input: Value) {
        let (Some(running), Some(control)) = (&self.running, &self.page.control) else {
            return;
        };
        if input
            .get("type")
            .and_then(Value::as_str)
            .is_some_and(|kind| control.accepts(kind))
        {
            running.wire.send(&input);
        }
    }

    /// A viewport that fills the panel follows the size of the stage.
    fn send_size(&self) {
        if self.current().is_some_and(Session::fills) && self.stage.size.width > px(0.) {
            self.send(json!({
                "type": "resize",
                "width": f32::from(self.stage.size.width).round(),
                "height": f32::from(self.stage.size.height).round(),
            }));
        }
    }

    /// The stage was drawn at `bounds` on a screen of `scale`.
    pub(super) fn measured(&mut self, bounds: Bounds<Pixels>, scale: f32, cx: &mut Context<Self>) {
        let resized = bounds.size != self.stage.size;
        self.stage = bounds;
        let device = |length: Pixels| (f32::from(length) * scale).round().max(1.) as u32;
        let (width, height) = (device(bounds.size.width), device(bounds.size.height));
        if resized {
            self.resize = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(RESIZE_AFTER).await;
                let _ = this.update(cx, |this, _| this.send_size());
            }));
        }
        match self.size {
            None => {
                self.size = Some((width, height));
                self.sync(cx);
            }
            Some((held_width, held_height)) if width > held_width || height > held_height => {
                self.size = Some((width.max(held_width), height.max(held_height)));
                self.grow = Some(cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(GROW_AFTER).await;
                    let _ = this.update(cx, |this, cx| {
                        if this.running.is_some()
                            && let Some(target) = this.target()
                        {
                            this.start(target, cx);
                        }
                    });
                }));
            }
            Some(_) => {}
        }
    }

    fn submit(&mut self, text: &str, cx: &mut Context<Self>) {
        let preference = |key: &str| {
            Live::get(cx)
                .and_then(|live| live.preferences().values().get(key)?.as_str())
                .unwrap_or_default()
                .to_owned()
        };
        let engine = preference("browserSearchEngine");
        let engine = if engine.is_empty() {
            "duckduckgo"
        } else {
            &engine
        };
        let template = resolve_search_url_template(engine, &preference("browserCustomSearchUrl"));
        match resolve_address_bar_input(text, Some(&template)) {
            Ok(url) => self.navigate(url, cx),
            Err(_) => {
                self.error = Some((strings::BAD_ADDRESS_TITLE, strings::BAD_ADDRESS.to_owned()));
                cx.notify();
            }
        }
    }

    /// Loads `url` in the tab, or in a new one.
    pub(super) fn navigate(&mut self, url: String, cx: &mut Context<Self>) {
        self.error = None;
        // Nothing moves without control, and an incognito visit is not kept.
        let moves = self.current().is_none() || self.has_control();
        if moves && !self.is_incognito(cx) {
            self.change_history(|visits| history::record(visits, &url, now_ms()), cx);
        }
        if self.current().is_some() {
            self.send(json!({ "type": "navigate", "url": url }));
            return;
        }
        let payload = open_payload(&self.thread_id, &url, cx);
        self.open(payload, cx);
    }

    /// Whether the page in front, or the one that would be opened, leaves no traces.
    fn is_incognito(&self, cx: &App) -> bool {
        match self.current() {
            Some(session) => session.profile_id == INCOGNITO,
            None => opens_incognito(cx),
        }
    }

    /// Names the visit after the page that was loaded.
    fn name_visit(&mut self, cx: &mut Context<Self>) {
        let incognito = self.is_incognito(cx);
        let Some(session) = self.current().filter(|_| !incognito) else {
            return;
        };
        let (url, title) = (session.nav.url().to_owned(), session.title.clone());
        self.change_history(
            |visits| {
                history::name(visits, &url, &title);
            },
            cx,
        );
    }

    fn read_history(&mut self, project: &str, cx: &App) {
        let stored = Live::get(cx).map(|live| live.preferences().values());
        let stored = stored.and_then(|values| values.get(history::PREFERENCE));
        self.visits = history::read(stored, project);
    }

    /// Changes the project's visits and keeps them.
    fn change_history(&mut self, change: impl FnOnce(&mut Vec<Visit>), cx: &mut Context<Self>) {
        let held = self.visits.clone();
        change(&mut self.visits);
        let (Some(project), _) = project(&self.thread_id, cx) else {
            return;
        };
        if self.visits == held {
            return;
        }
        let stored = Live::get(cx).map(|live| live.preferences().values());
        let stored = stored.and_then(|values| values.get(history::PREFERENCE));
        let value = history::write(stored, &project, &self.visits);
        // The list still holds here; only the next start would miss it.
        let _ = live::save_preferences(cx, &[(history::PREFERENCE, value)]);
        cx.notify();
    }

    /// Takes the session a call returned, or says why there is none.
    fn changed(
        &mut self,
        title: &'static str,
        result: Result<Value, DataError>,
        cx: &mut Context<Self>,
    ) {
        match result {
            Ok(snapshot) => self.sessions.put(&snapshot),
            Err(error) => self.error = Some((title, failure(&error))),
        }
        self.sync(cx);
    }

    /// `preview.adjust` of the active tab.
    fn adjust(&mut self, key: &'static str, value: Value, cx: &mut Context<Self>) {
        let Some(tab_id) = self.tab_id() else {
            return;
        };
        let mut payload = json!({ "threadId": self.thread_id, "tabId": tab_id });
        payload[key] = value;
        live::call(cx, "preview.adjust", payload, |this, result, cx| {
            this.changed(strings::CHANGE_FAILED, result, cx);
        });
    }

    fn set_viewport(&mut self, setting: Value, cx: &mut Context<Self>) {
        let Some(tab_id) = self.tab_id() else {
            return;
        };
        let payload = json!({ "threadId": self.thread_id, "tabId": tab_id, "viewport": setting });
        live::call(cx, "preview.resize", payload, |this, result, cx| {
            this.changed(strings::CHANGE_FAILED, result, cx);
        });
    }

    fn toggle_toolbar(&mut self, cx: &mut Context<Self>) {
        let Some(session) = self.current() else {
            return;
        };
        if !session.fills() {
            self.set_viewport(json!({ "_tag": "fill" }), cx);
            return;
        }
        // The default size, or the size the page has in the panel.
        let default = Live::get(cx)
            .and_then(|live| {
                live.preferences()
                    .values()
                    .get("browserDefaultViewport")
                    .cloned()
            })
            .filter(|viewport| viewport.get("_tag").is_some_and(|tag| tag != "fill"));
        let setting = default.unwrap_or_else(|| {
            let zoom = session.zoom;
            let size = |length: Pixels, fallback: u32| {
                let length = (f64::from(f32::from(length)) / zoom).round() as u32;
                if length == 0 {
                    fallback
                } else {
                    length.clamp(240, 3840)
                }
            };
            json!({
                "_tag": "freeform",
                "width": size(self.stage.size.width, 1024),
                "height": size(self.stage.size.height, 768),
            })
        });
        self.set_viewport(setting, cx);
    }

    fn apply_size(&mut self, cx: &mut Context<Self>) {
        let Some(held) = self.current().and_then(Session::fixed_size) else {
            return;
        };
        let read = |input: &Entity<InputState>| input.read(cx).value().trim().parse::<u32>().ok();
        let (Some(width), Some(height)) = (read(&self.width), read(&self.height)) else {
            return;
        };
        let fits = |length: u32| (240..=3840).contains(&length);
        if (width, height) != held && fits(width) && fits(height) {
            self.set_viewport(
                json!({ "_tag": "freeform", "width": width, "height": height }),
                cx,
            );
        }
    }

    /// Where `position` lies on the page, when this viewer may point there.
    fn page_point(&self, position: Point<Pixels>, clamp: bool) -> Option<(f64, f64)> {
        if !self.has_control() {
            return None;
        }
        let stage = (
            f32::from(self.stage.origin.x),
            f32::from(self.stage.origin.y),
            f32::from(self.stage.size.width),
            f32::from(self.stage.size.height),
        );
        model::page_point(
            (f32::from(position.x), f32::from(position.y)),
            stage,
            self.page.picture.size()?,
            self.page.viewport?,
            clamp,
        )
    }

    fn mouse(&self, action: &str, at: (f64, f64), button: &str, modifiers: u8) -> Value {
        json!({
            "type": "mouse",
            "action": action,
            "x": at.0,
            "y": at.1,
            "button": button,
            "buttons": self.pointer.buttons,
            "clickCount": if action == "move" { 0 } else { self.pointer.clicks },
            "modifiers": modifiers,
        })
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.focus, cx);
        if let MouseButton::Navigate(direction) = event.button {
            let delta = match direction {
                NavigationDirection::Back => -1,
                NavigationDirection::Forward => 1,
            };
            self.send(json!({ "type": "history", "delta": delta }));
            return;
        }
        let Some(at) = self.page_point(event.position, false) else {
            return;
        };
        self.caret = event.position - self.stage.origin;
        self.flush();
        let again = self
            .pointer
            .last_click
            .is_some_and(|(button, time, place)| {
                button == event.button
                    && time.elapsed() < MULTI_CLICK
                    && (place - event.position).magnitude() < 4.
            });
        self.pointer.clicks = if again { self.pointer.clicks + 1 } else { 1 };
        self.pointer.last_click = Some((event.button, std::time::Instant::now(), event.position));
        self.pointer.buttons |= bit(event.button);
        self.send(self.mouse("down", at, name(event.button), modifiers(&event.modifiers)));
    }

    fn mouse_up(&mut self, event: &MouseUpEvent) {
        if self.pointer.buttons & bit(event.button) == 0 {
            return;
        }
        self.flush();
        self.pointer.buttons &= !bit(event.button);
        if let Some(at) = self.page_point(event.position, true) {
            self.send(self.mouse("up", at, name(event.button), modifiers(&event.modifiers)));
        }
    }

    /// Moves and wheel steps go out once a frame, the newest of each.
    fn mouse_move(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(at) = self.page_point(event.position, self.pointer.buttons != 0) else {
            return;
        };
        let button = event.pressed_button.map_or("none", name);
        self.pointer.moved = Some(self.mouse("move", at, button, modifiers(&event.modifiers)));
        self.flush_next_frame(window, cx);
    }

    fn wheel(&mut self, event: &ScrollEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some(at) = self.page_point(event.position, false) else {
            return;
        };
        cx.stop_propagation();
        let delta = event.delta.pixel_delta(px(WHEEL_LINE));
        let held = |key: &str| {
            self.pointer
                .wheel
                .as_ref()
                .and_then(|wheel| wheel.get(key)?.as_f64())
                .unwrap_or(0.)
        };
        // The DOM counts down and right as positive, GPUI counts the other way.
        let delta_x = held("deltaX") - f64::from(f32::from(delta.x));
        let delta_y = held("deltaY") - f64::from(f32::from(delta.y));
        self.pointer.wheel = Some(json!({
            "type": "wheel",
            "x": at.0,
            "y": at.1,
            "deltaX": delta_x,
            "deltaY": delta_y,
            "modifiers": modifiers(&event.modifiers),
        }));
        self.flush_next_frame(window, cx);
    }

    fn flush_next_frame(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.pointer.flushing {
            self.pointer.flushing = true;
            cx.on_next_frame(window, |this, _, _| this.flush());
        }
    }

    fn flush(&mut self) {
        self.pointer.flushing = false;
        for input in [self.pointer.moved.take(), self.pointer.wheel.take()]
            .into_iter()
            .flatten()
        {
            self.send(input);
        }
    }

    fn key(
        &mut self,
        action: &str,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.has_control() {
            return;
        }
        let held = &keystroke.modifiers;
        if action == "up" {
            let Some(index) = self.pressed.iter().position(|key| *key == keystroke.key) else {
                return;
            };
            self.pressed.remove(index);
        }
        // A key typed now would wait in the page and act once its box is answered.
        if self.dialog_open() {
            return;
        }
        if keystroke.key == "escape" && held.shift {
            cx.stop_propagation();
            window.blur(cx);
            return;
        }
        let shortcut = held.control || held.platform;
        if shortcut && keystroke.key == "v" {
            if action == "down"
                && let Some(text) = cx.read_from_clipboard().and_then(|item| item.text())
            {
                self.send(json!({ "type": "text", "text": text }));
            }
            cx.stop_propagation();
            return;
        }
        let key = DomKey::read(&keystroke.key, keystroke.key_char.as_deref());
        let mut input = json!({
            "type": "key",
            "action": action,
            "key": key.key,
            "code": key.code,
            "modifiers": modifiers(held),
        });
        if let Some(code) = key.key_code {
            input["keyCode"] = code.into();
        }
        if action == "down"
            && let Some(text) = key.text(shortcut)
        {
            input["text"] = text.into();
        }
        // The app's own shortcuts are chords with Command or Control; those still reach it.
        if !shortcut {
            cx.stop_propagation();
        }
        if action == "down" && !self.pressed.contains(&keystroke.key) {
            self.pressed.push(keystroke.key.clone());
        }
        self.send(input);
    }

    fn dialog_open(&self) -> bool {
        let control = self.page.control.as_ref();
        control.is_some_and(|control| control.dialog.is_some())
    }

    fn answer_dialog(&mut self, accept: bool, cx: &App) {
        let control = self.page.control.as_ref();
        let Some(dialog) = control.and_then(|control| control.dialog.as_ref()) else {
            return;
        };
        let mut input = json!({ "type": "dialog", "accept": accept });
        if accept && dialog.prompts {
            input["promptText"] = self.prompt.read(cx).value().to_string().into();
        }
        self.send(input);
    }

    /// Enter accepts and Escape dismisses the page's box. Whether the key was one of them.
    fn dialog_key(
        &mut self,
        keystroke: &Keystroke,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.dialog_open() || !self.has_control() || keystroke.modifiers.modified() {
            return false;
        }
        match keystroke.key.as_str() {
            "escape" => self.answer_dialog(false, cx),
            // The field tells of its own Enter, and a focused button is pressed by it.
            "enter" if self.accept_focus.is_focused(window) || self.focus.is_focused(window) => {
                self.answer_dialog(true, cx);
            }
            _ => return false,
        }
        true
    }

    /// The keys that are about the browser itself and so do not reach the page.
    fn shortcut(
        &mut self,
        keystroke: &Keystroke,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let held = &keystroke.modifiers;
        let pressed = ModifierState {
            control: held.control,
            alt: held.alt,
            shift: held.shift,
            platform: held.platform,
        };
        let context = ShortcutContext {
            preview_focus: true,
            right_panel_open: true,
            ..ShortcutContext::default()
        };
        let keymap = shortcuts::keymap(cx);
        let command =
            keymap.command_for(&keystroke.key, pressed, context, cfg!(target_os = "macos"));
        let zoom = self.current().map_or(1., |session| session.zoom);
        let zoom = match command {
            Some("preview.refresh") => {
                self.send(json!({ "type": "reload" }));
                return true;
            }
            Some("preview.focusUrl") => {
                self.address.update(cx, |input, cx| input.focus(window, cx));
                return true;
            }
            Some("preview.zoomIn") => model::step_zoom(zoom, true),
            Some("preview.zoomOut") => model::step_zoom(zoom, false),
            Some("preview.resetZoom") => 1.,
            _ => return false,
        };
        self.adjust("zoomFactor", zoom.into(), cx);
        true
    }

    fn choose_files(&mut self, id: String, multiple: bool, cx: &mut Context<Self>) {
        let chosen = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple,
            prompt: None,
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = chosen.await else {
                return;
            };
            let files = cx
                .background_executor()
                .spawn(async move {
                    paths
                        .into_iter()
                        .map(|path| {
                            let name = path
                                .file_name()
                                .map_or_else(|| "file".into(), |name| name.to_string_lossy());
                            Ok((name.into_owned(), std::fs::read(&path)?))
                        })
                        .collect::<std::io::Result<Vec<_>>>()
                })
                .await;
            let _ = this.update(cx, |this, cx| match files {
                Ok(files) => this.answer_chooser(id, files, cx),
                Err(error) => {
                    this.error = Some((strings::UPLOAD_FAILED, error.to_string()));
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn answer_chooser(
        &mut self,
        id: String,
        files: Vec<(String, Vec<u8>)>,
        cx: &mut Context<Self>,
    ) {
        let Some(tab_id) = self.tab_id() else {
            return;
        };
        self.page.chooser = None;
        cx.notify();
        let thread_id = self.thread_id.clone();
        wire::request(
            cx,
            move |session| async move {
                session
                    .http()
                    .preview_upload(&thread_id, &tab_id, &id, files)
                    .await
                    .map_err(|error| error.to_string())
            },
            |this, result: Result<(), String>, cx| {
                if let Err(error) = result {
                    this.error = Some((strings::UPLOAD_FAILED, error));
                    cx.notify();
                }
            },
        );
    }

    /// Fetches the file and asks where to keep it. The notice stays until that worked.
    fn save_download(&mut self, download: Download, cx: &mut Context<Self>) {
        let thread_id = self.thread_id.clone();
        let Download { tab_id, id, .. } = download.clone();
        wire::request(
            cx,
            move |session| async move {
                session
                    .http()
                    .preview_download(&thread_id, &tab_id, &id, MAX_DOWNLOAD)
                    .await
                    .map_err(|error| error.to_string())
            },
            move |this, result: Result<Vec<u8>, String>, cx| match result {
                Ok(bytes) => this.keep_download(download, bytes, cx),
                Err(error) => {
                    this.error = Some((strings::DOWNLOAD_FAILED, error));
                    cx.notify();
                }
            },
        );
    }

    pub(super) fn keep_download(
        &mut self,
        download: Download,
        bytes: Vec<u8>,
        cx: &mut Context<Self>,
    ) {
        let folder = std::env::home_dir().unwrap_or_default();
        let chosen = cx.prompt_for_new_path(&folder, Some(&download.file_name));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = chosen.await else {
                return;
            };
            let written = cx
                .background_executor()
                .spawn(async move { std::fs::write(path, bytes) })
                .await;
            let _ = this.update(cx, |this, cx| {
                match written {
                    Ok(()) => this.downloads.retain(|held| held.id != download.id),
                    Err(error) => {
                        this.error = Some((strings::DOWNLOAD_FAILED, error.to_string()));
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn focus_box(&self, prompts: bool, window: &mut Window, cx: &mut Context<Self>) {
        if prompts {
            self.prompt.update(cx, |input, cx| input.focus(window, cx));
        } else {
            window.focus(&self.accept_focus, cx);
        }
    }

    /// Writes into the fields what the server said last.
    fn fill_fields(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let url = self
            .current()
            .map(|session| session.nav.url().to_owned())
            .unwrap_or_default();
        if url != self.address_url {
            self.address_url.clone_from(&url);
            self.address
                .update(cx, |input, cx| input.set_value(url, window, cx));
        }
        let asked = self
            .page
            .control
            .as_ref()
            .filter(|_| self.has_control())
            .and_then(|control| control.dialog.as_ref());
        let prompts = asked.is_some_and(|dialog| dialog.prompts);
        let asked = asked.map(|dialog| (dialog.message.clone(), dialog.default_value.clone()));
        if asked != self.asked {
            self.asked.clone_from(&asked);
            let opened = asked.is_some();
            let value = asked.map(|(_, value)| value).unwrap_or_default();
            self.prompt
                .update(cx, |input, cx| input.set_value(value, window, cx));
            // The box takes the keyboard from the page only, so that no words typed elsewhere
            // go into it, and gives it back to where it was.
            let inside = self.dialog_focus.contains_focused(window, cx);
            if opened {
                let ours = inside
                    || self.focus.is_focused(window)
                    || self.address.focus_handle(cx).is_focused(window);
                if !inside {
                    self.returns = window.focused(cx);
                }
                if ours {
                    cx.defer_in(window, move |this, window, cx| {
                        this.focus_box(prompts, window, cx);
                    });
                }
            } else if inside {
                let back = self.returns.take().unwrap_or_else(|| self.focus.clone());
                window.focus(&back, cx);
            }
        }
        let size = self.current().and_then(Session::fixed_size);
        if size != self.toolbar_size {
            self.toolbar_size = size;
            if let Some((width, height)) = size {
                self.width.update(cx, |input, cx| {
                    input.set_value(width.to_string(), window, cx);
                });
                self.height.update(cx, |input, cx| {
                    input.set_value(height.to_string(), window, cx);
                });
            }
        }
    }

    fn profile_name(&self, id: &str, cx: &App) -> String {
        match id {
            "default" => strings::DEFAULT_PROFILE.to_owned(),
            INCOGNITO => strings::INCOGNITO_PROFILE.to_owned(),
            id => Live::get(cx)
                .and_then(|live| {
                    live.preferences()
                        .values()
                        .get("browserProfiles")?
                        .as_array()?
                        .iter()
                        .find(|profile| profile.get("id").and_then(Value::as_str) == Some(id))?
                        .get("name")?
                        .as_str()
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| strings::REMOVED_PROFILE.to_owned()),
        }
    }

    fn render_address_bar(
        &self,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let session = self.current();
        // A tab on the server moves only for the viewer who has control.
        let locked = session.is_some() && !self.has_control();
        let loading = session.is_some_and(|it| matches!(it.nav, Nav::Loading { .. }));
        let url = session
            .map(|it| it.nav.url().to_owned())
            .unwrap_or_default();
        let typing = self.address.focus_handle(cx).is_focused(window);
        let view = cx.entity();
        let menu = session.map(|session| Menu {
            view: view.clone(),
            fills: session.fills(),
            color_scheme: session.color_scheme.clone(),
            zoom: session.zoom,
            profile: self.profile_name(&session.profile_id, cx),
        });
        let history = |delta: i32| {
            cx.listener(move |this: &mut Self, _: &ClickEvent, _, _| {
                this.send(json!({ "type": "history", "delta": delta }));
            })
        };
        toolbar(theme, window)
            .px_2()
            .child(
                tool_button("browser-back", AssetIcon::ArrowLeft, strings::BACK, false)
                    .disabled(locked || !session.is_some_and(|it| it.can_go_back))
                    .on_click(history(-1)),
            )
            .child(
                tool_button(
                    "browser-forward",
                    AssetIcon::ArrowRight,
                    strings::FORWARD,
                    false,
                )
                .disabled(locked || !session.is_some_and(|it| it.can_go_forward))
                .on_click(history(1)),
            )
            .child(if loading {
                tool_button("browser-stop", AssetIcon::X, strings::STOP, false)
                    .disabled(locked)
                    .on_click(cx.listener(|this, _, _, _| {
                        this.send(json!({ "type": "stopLoading" }));
                    }))
            } else {
                tool_button(
                    "browser-refresh",
                    AssetIcon::RotateCw,
                    strings::REFRESH,
                    false,
                )
                .disabled(locked || url.is_empty())
                .on_click(cx.listener(|this, _, _, _| this.send(json!({ "type": "reload" }))))
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .flex_1()
                    .min_w_0()
                    .h(px(28.))
                    .rounded(theme.sizes.radius_md)
                    .border_1()
                    .border_color(if typing {
                        theme.colors.ring
                    } else {
                        transparent_black()
                    })
                    .hover(|field| field.bg(theme.colors.accent.opacity(0.4)))
                    .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                        if event.keystroke.key == "escape" {
                            // Filled again from the page's address at the next draw.
                            this.address_url = String::from("\0");
                            window.focus(&this.focus, cx);
                            cx.notify();
                        }
                    }))
                    .child(
                        InputField::new("browser-address", self.address.clone())
                            .size(InputSize::Sm)
                            .borderless()
                            .disabled(locked)
                            .aria_label(strings::ADDRESS),
                    ),
            )
            .child(
                tool_button(
                    "browser-external",
                    AssetIcon::ExternalLink,
                    strings::OPEN_EXTERNAL,
                    false,
                )
                .disabled(url.is_empty())
                .on_click(move |_, _, cx| cx.open_url(&url)),
            )
            .when_some(menu, |bar, menu| {
                bar.child(
                    menu_button("browser-more")
                        .icon(Icon::new(AssetIcon::Ellipsis))
                        .accessibility_label(strings::MENU)
                        .tooltip(strings::MORE)
                        .dropdown_menu(move |popup, window, cx| menu.build(popup, window, cx)),
                )
            })
            .into_any_element()
    }

    fn render_control_bar(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let control = self.page.control.as_ref();
        let label = match control {
            None => strings::CONNECTING,
            Some(control) if !control.can_operate => strings::READ_ONLY,
            Some(control) => match control.controller {
                Controller::You => strings::YOU_HAVE_CONTROL,
                Controller::Agent => strings::AGENT_HAS_CONTROL,
                Controller::AnotherViewer => strings::ANOTHER_HAS_CONTROL,
                Controller::Unclaimed => strings::WATCHING,
            },
        };
        let button = control
            .filter(|control| control.can_operate)
            .map(|control| {
                let (label, kind) = if control.controller == Controller::You {
                    (strings::RELEASE_CONTROL, "releaseControl")
                } else {
                    (strings::TAKE_CONTROL, "takeControl")
                };
                Button::new("browser-control")
                    .label(label)
                    .size(ButtonSize::Xs)
                    .variant(ButtonVariant::Outline)
                    .disabled(control.controller == Controller::AnotherViewer)
                    .on_click(cx.listener(move |this, _, _, _| this.send(json!({ "type": kind }))))
            });
        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_between()
            .gap_2()
            .px_2()
            .py_1()
            .h(px(34.))
            .border_b_1()
            .border_color(theme.colors.border)
            .child(
                div()
                    .id("browser-status")
                    .role(Role::Status)
                    .aria_label(label)
                    .text_xs()
                    .text_color(theme.colors.muted_foreground)
                    .child(label),
            )
            .children(button)
            .into_any_element()
    }

    fn render_device_toolbar(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let session = self.current()?;
        let (width, height) = session.fixed_size()?;
        let preset = session
            .viewport
            .get("presetId")
            .and_then(Value::as_str)
            .and_then(|id| {
                PREVIEW_VIEWPORT_PRESET_DEFINITIONS
                    .iter()
                    .find(|preset| preset.0 == id)
            });
        let chosen = preset.map(|preset| preset.0);
        let view = cx.entity();
        let presets = menu_button("browser-preset")
            .label(preset.map_or(strings::RESPONSIVE, |preset| preset.1.label))
            .accessibility_label(strings::DEVICE_PRESET)
            .dropdown_menu(move |menu, _, _| {
                let freeform = json!({ "_tag": "freeform", "width": width, "height": height });
                let menu = menu.scrollable(true).max_h(px(320.)).item(viewport_item(
                    &view,
                    strings::RESPONSIVE.to_owned(),
                    chosen.is_none(),
                    freeform,
                ));
                PREVIEW_VIEWPORT_PRESET_DEFINITIONS
                    .iter()
                    .fold(menu, |menu, (id, preset)| {
                        let setting = json!({
                            "_tag": "preset",
                            "presetId": id,
                            "width": preset.width,
                            "height": preset.height,
                        });
                        menu.item(viewport_item(
                            &view,
                            format!("{}  {}", preset.label, preset.detail),
                            chosen == Some(*id),
                            setting,
                        ))
                    })
            });
        let field = |id: &'static str, state: &Entity<InputState>, label: &'static str| {
            div().w(px(60.)).child(
                InputField::new(id, state.clone())
                    .size(InputSize::Sm)
                    .aria_label(label),
            )
        };
        let rotated = {
            let mut setting = session.viewport.clone();
            setting["width"] = height.into();
            setting["height"] = width.into();
            setting
        };
        Some(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap_1()
                .px_1p5()
                .py_0p5()
                .border_b_1()
                .border_color(theme.colors.border.opacity(0.7))
                .when(self.stage.size.width >= px(560.), |bar| {
                    bar.child(
                        div()
                            .text_size(theme.typography.text_2xs)
                            .text_color(theme.colors.muted_foreground)
                            .child(strings::DIMENSIONS),
                    )
                })
                .child(presets)
                .child(field("browser-width", &self.width, strings::WIDTH))
                .child(
                    div()
                        .text_xs()
                        .text_color(theme.colors.muted_foreground)
                        .child("×"),
                )
                .child(field("browser-height", &self.height, strings::HEIGHT))
                .child(
                    tool_button(
                        "browser-rotate",
                        AssetIcon::RotateCw,
                        strings::ROTATE,
                        false,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_viewport(rotated.clone(), cx);
                    })),
                )
                .child(div().flex_1())
                .child(
                    tool_button(
                        "browser-toolbar-close",
                        AssetIcon::X,
                        strings::CLOSE_TOOLBAR,
                        false,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.set_viewport(json!({ "_tag": "fill" }), cx);
                    })),
                )
                .into_any_element(),
        )
    }

    /// The picture, and what lies over it.
    fn render_stage(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let view = cx.entity().downgrade();
        let painted = cx.entity();
        let focus = self.focus.clone();
        let drawn = self.stage;
        let measure = canvas(
            move |bounds, window, cx| {
                if bounds != drawn {
                    let scale = window.scale_factor();
                    let view = view.clone();
                    cx.defer(move |cx| {
                        let _ = view.update(cx, |this, cx| this.measured(bounds, scale, cx));
                    });
                }
            },
            move |bounds, _, window, cx| {
                window.handle_input(
                    &focus,
                    ElementInputHandler::new(bounds, painted.clone()),
                    cx,
                );
            },
        )
        .absolute()
        .size_full();
        let picture = self.page.picture.image().map(|image| {
            img(ImageSource::Render(image))
                .size_full()
                .object_fit(ObjectFit::Contain)
        });
        let mut stage = div()
            .id("browser-page")
            .role(Role::Group)
            .aria_label(strings::PAGE)
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .on_any_mouse_down(cx.listener(Self::mouse_down))
            .on_mouse_move(cx.listener(Self::mouse_move))
            .on_scroll(cx.listener(Self::wheel))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if this.dialog_key(&event.keystroke, window, cx) {
                    cx.stop_propagation();
                    return;
                }
                // A field of a box over the page has its keys to itself.
                if !this.focus.is_focused(window) {
                    return;
                }
                if this.shortcut(&event.keystroke, window, cx) {
                    cx.stop_propagation();
                    return;
                }
                this.key("down", &event.keystroke, window, cx);
            }))
            .on_key_up(cx.listener(|this, event: &KeyUpEvent, window, cx| {
                if !this.focus.is_focused(window) {
                    return;
                }
                this.key("up", &event.keystroke, window, cx);
            }));
        for button in [MouseButton::Left, MouseButton::Middle, MouseButton::Right] {
            stage = stage
                .on_mouse_up(
                    button,
                    cx.listener(|this, event, _, _| this.mouse_up(event)),
                )
                .on_mouse_up_out(
                    button,
                    cx.listener(|this, event, _, _| this.mouse_up(event)),
                );
        }
        stage
            .child(measure)
            .children(picture)
            .children(self.composing.as_ref().map(|text| {
                div()
                    .absolute()
                    .left(self.caret.x)
                    .top(self.caret.y)
                    .px_1()
                    .rounded(px(4.))
                    .border_1()
                    .border_color(theme.colors.border)
                    .bg(theme.colors.popover)
                    .text_color(theme.colors.popover_foreground)
                    .child(text.clone())
            }))
            .children(self.render_agent_pointer(theme))
            .children(self.render_over(theme, cx))
            .test_support()
            .into_any_element()
    }

    /// Where the agent or another viewer points.
    fn render_agent_pointer(&self, theme: &Theme) -> Option<AnyElement> {
        if self.has_control() {
            return None;
        }
        let (x, y) = self.page.pointer?;
        let (page_width, page_height) = self.page.viewport?;
        let (width, height) = self.page.picture.size()?;
        let stage = (
            f32::from(self.stage.size.width),
            f32::from(self.stage.size.height),
        );
        let fit = (stage.0 / width).min(stage.1 / height);
        let place = |length: f32, drawn: f32, point: f64, of: f64| {
            px((length - drawn) / 2. + drawn * (point / of) as f32)
        };
        Some(
            div()
                .absolute()
                .left(place(stage.0, width * fit, x, page_width))
                .top(place(stage.1, height * fit, y, page_height))
                .child(
                    Icon::new(AssetIcon::MousePointer2)
                        .size(px(16.))
                        .text_color(theme.colors.primary),
                )
                .into_any_element(),
        )
    }

    /// Why there is no picture, or what the page asks.
    fn render_over(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let button = |id: &'static str, label: &'static str, variant: ButtonVariant| {
            Button::new(id)
                .label(label)
                .size(ButtonSize::Sm)
                .variant(variant)
        };
        let cover = |id: &'static str, children: Vec<AnyElement>| {
            div()
                .id(id)
                .absolute()
                .inset_0()
                .occlude()
                // What is done to it is not done to the page under it.
                .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
                .on_mouse_move(|_, _, cx| cx.stop_propagation())
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap_2()
                .p_4()
                .bg(theme.colors.background.opacity(0.92))
                .text_xs()
                .text_center()
                .children(children)
                .into_any_element()
        };
        let line = |text: SharedString| {
            div()
                .w_full()
                .max_w(px(384.))
                .child(text)
                .into_any_element()
        };
        if let Some(ended) = &self.page.ended {
            let (words, command, label) = match ended {
                Ended::HostSetup { need, command } => (
                    match need {
                        HostNeed::Sandbox => strings::HOST_SANDBOX,
                        HostNeed::Libraries => strings::HOST_LIBRARIES,
                    },
                    Some(command.clone()),
                    strings::TRY_AGAIN,
                ),
                Ended::Refused => (strings::REFUSED, None, strings::RECONNECT),
            };
            let command = command.map(|command| {
                div()
                    .px_2()
                    .py_1()
                    .rounded(theme.sizes.radius_md)
                    .bg(theme.colors.muted)
                    .font_family(super::super::shared::code_font(cx))
                    .child(command)
                    .into_any_element()
            });
            let retry = button("browser-restart", label, ButtonVariant::Outline)
                .on_click(cx.listener(|this, _, _, cx| this.restart(cx)));
            let children = [
                Some(line(words.into())),
                command,
                Some(retry.into_any_element()),
            ];
            return Some(cover(
                "browser-ended",
                children.into_iter().flatten().collect(),
            ));
        }
        if let Some((id, multiple)) = self.page.chooser.clone() {
            let (words, choose) = if multiple {
                (strings::ASKS_FILES, strings::CHOOSE_FILES)
            } else {
                (strings::ASKS_FILE, strings::CHOOSE_FILE)
            };
            let cancel = id.clone();
            let buttons = div()
                .flex()
                .gap_2()
                .child(
                    button(
                        "browser-chooser-cancel",
                        strings::CANCEL,
                        ButtonVariant::Outline,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.answer_chooser(cancel.clone(), Vec::new(), cx);
                    })),
                )
                .child(
                    button("browser-chooser-choose", choose, ButtonVariant::Default).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.choose_files(id.clone(), multiple, cx);
                        }),
                    ),
                );
            return Some(cover(
                "browser-chooser",
                vec![line(words.into()), buttons.into_any_element()],
            ));
        }
        if let Some(dialog) = self
            .page
            .control
            .as_ref()
            .and_then(|control| control.dialog.as_ref())
        {
            let mut children = vec![line(dialog.message.clone().into())];
            let prompts = dialog.prompts;
            if self.has_control() {
                if dialog.prompts {
                    children.push(
                        div()
                            .id("browser-prompt-field")
                            .test_support()
                            .w(px(256.))
                            .child(
                                InputField::new("browser-prompt", self.prompt.clone())
                                    .size(InputSize::Sm)
                                    .aria_label(strings::DIALOG_RESPONSE),
                            )
                            .into_any_element(),
                    );
                }
                let answer = |accept: bool| {
                    move |this: &mut Self,
                          _: &ClickEvent,
                          _: &mut Window,
                          cx: &mut Context<Self>| this.answer_dialog(accept, cx)
                };
                children.push(
                    div()
                        .flex()
                        .gap_2()
                        .child(
                            button("browser-dismiss", strings::DISMISS, ButtonVariant::Outline)
                                .on_click(cx.listener(answer(false))),
                        )
                        .child(
                            div()
                                .track_focus(&self.accept_focus)
                                .rounded(theme.sizes.radius_md)
                                .border_1()
                                .border_color(transparent_black())
                                .focus(|button| button.border_color(theme.colors.ring))
                                .child(
                                    button(
                                        "browser-accept",
                                        strings::ACCEPT,
                                        ButtonVariant::Default,
                                    )
                                    .on_click(cx.listener(answer(true))),
                                ),
                        )
                        .into_any_element(),
                );
            } else {
                children.push(line(strings::RESPOND.into()));
            }
            return Some(
                div()
                    .id("browser-dialog-box")
                    .role(Role::Dialog)
                    .aria_label(strings::DIALOG)
                    .track_focus(&self.dialog_focus)
                    // A click into a box that did not get the keyboard gives it to the box.
                    .capture_any_mouse_down(cx.listener(move |this, _, window, cx| {
                        if this.has_control() && !this.dialog_focus.contains_focused(window, cx) {
                            this.focus_box(prompts, window, cx);
                        }
                    }))
                    .absolute()
                    .inset_0()
                    .child(cover("browser-dialog", children))
                    .into_any_element(),
            );
        }
        (self.page.stalled && self.page.picture.image().is_none())
            .then(|| cover("browser-stalled", vec![line(strings::NOT_DRAWING.into())]))
    }

    fn render_empty(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        if self.servers.is_empty() && self.visits.is_empty() {
            return Empty::new("browser-empty")
                .icon(Icon::new(AssetIcon::Globe), EmptyMediaVariant::Icon)
                .title(strings::EMPTY_TITLE)
                .description(strings::EMPTY_TEXT)
                .into_any_element();
        }
        // A tab on the server moves only for the viewer who has control.
        let locked = self.current().is_some() && !self.has_control();
        let rows = self
            .servers
            .iter()
            .map(|server| {
                let url = server.url.clone();
                ListRow::new(
                    format!("browser-server-{}", server.address),
                    server.title.clone(),
                )
                .icon(IconName::Globe)
                .description(server.address.clone())
                .disabled(locked)
                .on_click(cx.listener(move |this, _, _, cx| this.navigate(url.clone(), cx)))
            })
            .collect::<Vec<_>>();
        let now = now_ms();
        let recent = self
            .visits
            .iter()
            .take(8)
            .enumerate()
            .map(|(index, visit)| {
                let label = history::label(&visit.url);
                let ago = model::ago(visit.at, now);
                let (title, detail) = match &visit.title {
                    Some(title) => (title.clone(), format!("{label} · {ago}")),
                    None => (label.clone(), ago),
                };
                let url = visit.url.clone();
                let removed = visit.url.clone();
                ListRow::new(format!("browser-recent-{index}"), title)
                    .icon(IconName::Globe)
                    .description(detail)
                    .disabled(locked)
                    .on_click(cx.listener(move |this, _, _, cx| this.navigate(url.clone(), cx)))
                    .action(
                        tool_button(
                            format!("browser-forget-{index}"),
                            AssetIcon::X,
                            strings::REMOVE_RECENT.replace("{url}", &label),
                            false,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            // The row under the button would open the address.
                            cx.stop_propagation();
                            this.change_history(
                                |visits| visits.retain(|visit| visit.url != removed),
                                cx,
                            );
                        })),
                    )
            })
            .collect::<Vec<_>>();
        let heading = |icon: AssetIcon, words: &'static str| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .text_sm()
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.colors.muted_foreground)
                .child(Icon::new(icon).size(px(16.)))
                .child(words)
        };
        let group = || {
            div()
                .flex()
                .flex_col()
                .border_1()
                .border_color(theme.colors.border)
                .rounded(theme.sizes.radius_md)
        };
        let section = || div().flex().flex_col().gap_3();
        div()
            .id("browser-servers")
            .size_full()
            .overflow_y_scroll()
            .px_5()
            .py_8()
            .child(
                div()
                    .mx_auto()
                    .max_w(px(576.))
                    .flex()
                    .flex_col()
                    .gap_6()
                    .when(!recent.is_empty(), |column| {
                        column.child(
                            section()
                                .child(heading(AssetIcon::RotateCcwClock, strings::RECENTLY_USED))
                                .child(group().children(recent)),
                        )
                    })
                    .when(!self.servers.is_empty(), |column| {
                        column.child(
                            section()
                                .child(heading(AssetIcon::RadioTower, strings::LOCAL_SERVERS))
                                .child(group().children(rows))
                                .child(
                                    div()
                                        .px_1()
                                        .text_xs()
                                        .text_color(theme.colors.muted_foreground)
                                        .child(strings::SELECT_SERVER),
                                ),
                        )
                    }),
            )
            .into_any_element()
    }

    /// A load that failed, or a file that came instead of a page.
    fn render_failed(&self, nav: &Nav, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Nav::Failed {
            url,
            code,
            description,
            download,
        } = nav
        else {
            return div().into_any_element();
        };
        let host = model::host_of(url).to_owned();
        let has_control = self.has_control();
        let button = |id: &'static str, label: &'static str, variant: ButtonVariant| {
            Button::new(id)
                .label(label)
                .size(ButtonSize::Sm)
                .variant(variant)
        };
        let muted = theme.colors.muted_foreground;
        // `PreviewUnreachable.tsx`: the words at the top, the buttons at the bottom.
        let page = |icon: AssetIcon, heading: &'static str| {
            div()
                .id("browser-failed")
                .role(Role::Alert)
                .size_full()
                .overflow_y_scroll()
                .flex()
                .flex_col()
                .w_full()
                .max_w(px(576.))
                .mx_auto()
                .px_8()
                .py_16()
                .child(
                    Icon::new(icon)
                        .size(px(48.))
                        .flex_none()
                        .mb_6()
                        .text_color(muted.opacity(0.7)),
                )
                .child(
                    div()
                        .mb_3()
                        .text_2xl()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(heading),
                )
        };
        let text = |words: String| div().text_sm().text_color(muted).child(words);
        let actions = || div().flex().items_center().gap_2().mt_auto().pt_8();
        if let Some((id, file_name)) = download {
            let words = strings::NOT_SHOWN_TEXT
                .replace("{fileName}", file_name)
                .replace("{host}", &host);
            let (open, id, file_name) = (url.clone(), id.clone(), file_name.clone());
            return page(AssetIcon::FileText, strings::NOT_SHOWN)
                .child(text(words))
                .child(
                    actions()
                        .child(div().flex_1())
                        .child(
                            button(
                                "browser-open-external",
                                strings::OPEN_IN_BROWSER,
                                ButtonVariant::Outline,
                            )
                            .on_click(move |_, _, cx| cx.open_url(&open)),
                        )
                        .child(
                            button(
                                "browser-download",
                                strings::DOWNLOAD,
                                ButtonVariant::Default,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    if let Some(tab_id) = this.tab_id() {
                                        let download = Download {
                                            tab_id,
                                            id: id.clone(),
                                            file_name: file_name.clone(),
                                        };
                                        this.save_download(download, cx);
                                    }
                                },
                            )),
                        ),
                )
                .into_any_element();
        }
        let reason = strings::UNREACHABLE_HOST
            .replace("{host}", &host)
            .replace("{reason}", model::friendly_reason(description));
        let error = if description.is_empty() {
            let code = code.unsigned_abs();
            if code == 0 {
                "ERR_FAILED".to_owned()
            } else {
                format!("ERR_{code}")
            }
        } else {
            description.clone()
        };
        let checks = [
            strings::CHECK_CONNECTION,
            strings::CHECK_SERVER,
            strings::CHECK_PROXY,
        ];
        page(AssetIcon::CircleAlert, strings::UNREACHABLE)
            .child(text(reason))
            .when(self.details, |page| {
                page.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_1()
                        .mt_6()
                        .p_4()
                        .rounded(theme.sizes.radius_lg)
                        .border_1()
                        .border_color(theme.colors.border)
                        .bg(theme.colors.muted.opacity(0.4))
                        .text_sm()
                        .text_color(muted)
                        .child(
                            div()
                                .mb_1()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(theme.colors.foreground)
                                .child(strings::TRY),
                        )
                        .children(checks.map(|check| div().pl_3().child(format!("• {check}")))),
                )
            })
            .child(
                div()
                    .mt_8()
                    .text_xs()
                    .text_color(muted.opacity(0.7))
                    .child(error.to_uppercase()),
            )
            .child(
                actions()
                    .child(
                        button(
                            "browser-details",
                            if self.details {
                                strings::HIDE_DETAILS
                            } else {
                                strings::DETAILS
                            },
                            ButtonVariant::Outline,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.details = !this.details;
                            cx.notify();
                        })),
                    )
                    .child(div().flex_1())
                    .child(
                        button("browser-reload", strings::RELOAD, ButtonVariant::Default)
                            .disabled(!has_control)
                            .on_click(
                                cx.listener(|this, _, _, _| this.send(json!({ "type": "reload" }))),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn render_notices(&self, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut notices = Vec::new();
        if let Some((title, detail)) = &self.error {
            notices.push(
                notice(format!("{title}: {detail}"), theme)
                    .id("browser-error")
                    .role(Role::Alert)
                    .cursor_pointer()
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.error = None;
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        for (index, download) in self.downloads.iter().enumerate() {
            let words = strings::DOWNLOADED.replace("{fileName}", &download.file_name);
            let (save, dismissed) = (download.clone(), download.id.clone());
            notices.push(
                notice(words, theme)
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(div().flex_1())
                    .child(
                        Button::new(format!("browser-save-{index}"))
                            .label(strings::SAVE)
                            .size(ButtonSize::Xs)
                            .variant(ButtonVariant::Outline)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.save_download(save.clone(), cx);
                            })),
                    )
                    .child(
                        tool_button(
                            format!("browser-download-dismiss-{index}"),
                            AssetIcon::X,
                            strings::DISMISS,
                            false,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.downloads.retain(|held| held.id != dismissed);
                            cx.notify();
                        })),
                    )
                    .into_any_element(),
            );
        }
        notices
    }
}

/// What the menu of the tab shows.
struct Menu {
    view: Entity<BrowserView>,
    fills: bool,
    color_scheme: String,
    zoom: f64,
    profile: String,
}

impl Menu {
    fn build(
        &self,
        menu: PopupMenu,
        window: &mut Window,
        cx: &mut Context<PopupMenu>,
    ) -> PopupMenu {
        let item = |label: String, act: fn(&mut BrowserView, &mut Context<BrowserView>)| {
            let view = self.view.clone();
            PopupMenuItem::new(label).on_click(move |_, _, cx| view.update(cx, act))
        };
        let toolbar = if self.fills {
            strings::SHOW_TOOLBAR
        } else {
            strings::HIDE_TOOLBAR
        };
        let (view, scheme, zoom) = (self.view.clone(), self.color_scheme.clone(), self.zoom);
        let zoom_view = view.clone();
        menu.item(item(strings::HARD_RELOAD.to_owned(), |this, cx| {
            this.adjust("hardReload", true.into(), cx);
        }))
        .item(item(toolbar.to_owned(), BrowserView::toggle_toolbar))
        .submenu(strings::APPEARANCE, window, cx, move |menu, _, _| {
            [
                ("system", strings::SYSTEM),
                ("light", strings::LIGHT),
                ("dark", strings::DARK),
            ]
            .into_iter()
            .fold(menu, |menu, (value, label)| {
                let view = view.clone();
                menu.item(PopupMenuItem::new(label).checked(scheme == value).on_click(
                    move |_, _, cx| {
                        view.update(cx, |this, cx| {
                            this.adjust("colorScheme", value.into(), cx);
                        });
                    },
                ))
            })
        })
        .submenu(strings::ZOOM, window, cx, move |menu, _, _| {
            let step = |label: String, factor: f64| {
                let view = zoom_view.clone();
                PopupMenuItem::new(label).on_click(move |_, _, cx| {
                    view.update(cx, |this, cx| this.adjust("zoomFactor", factor.into(), cx));
                })
            };
            menu.label(format!("{:.0}%", zoom * 100.))
                .item(step(
                    strings::ZOOM_OUT.to_owned(),
                    model::step_zoom(zoom, false),
                ))
                .item(step(
                    strings::ZOOM_IN.to_owned(),
                    model::step_zoom(zoom, true),
                ))
                .item(step(strings::RESET_ZOOM.to_owned(), 1.))
        })
        .separator()
        .label(strings::PROFILE.replace("{name}", &self.profile))
        .item(item(strings::CLEAR_COOKIES.to_owned(), |this, cx| {
            this.adjust("clear", "cookies".into(), cx);
        }))
        .item(item(strings::CLEAR_CACHE.to_owned(), |this, cx| {
            this.adjust("clear", "cache".into(), cx);
        }))
    }
}

fn viewport_item(
    view: &Entity<BrowserView>,
    label: String,
    checked: bool,
    setting: Value,
) -> PopupMenuItem {
    let view = view.clone();
    PopupMenuItem::new(label)
        .checked(checked)
        .on_click(move |_, _, cx| {
            view.update(cx, |this, cx| this.set_viewport(setting.clone(), cx));
        })
}

fn name(button: MouseButton) -> &'static str {
    match button {
        MouseButton::Left => "left",
        MouseButton::Middle => "middle",
        MouseButton::Right => "right",
        MouseButton::Navigate(_) => "none",
    }
}

/// The button's bit in `MouseEvent.buttons`.
fn bit(button: MouseButton) -> u8 {
    match button {
        MouseButton::Left => 1,
        MouseButton::Right => 2,
        MouseButton::Middle => 4,
        MouseButton::Navigate(_) => 0,
    }
}

/// `previewStreamModifiers`
fn modifiers(held: &Modifiers) -> u8 {
    u8::from(held.alt)
        | u8::from(held.control) << 1
        | u8::from(held.platform) << 2
        | u8::from(held.shift) << 3
}

/// Text typed through an input method is composed over the page and sent once on commit.
impl EntityInputHandler for BrowserView {
    fn text_for_range(
        &mut self,
        _: std::ops::Range<usize>,
        _: &mut Option<std::ops::Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        None
    }

    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: 0..0,
            reversed: false,
        })
    }

    fn marked_text_range(
        &self,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<std::ops::Range<usize>> {
        self.composing
            .as_ref()
            .map(|text| 0..text.encode_utf16().count())
    }

    fn unmark_text(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.composing.take().is_some() {
            cx.notify();
        }
    }

    fn replace_text_in_range(
        &mut self,
        _: Option<std::ops::Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let had_composition = self.composing.take().is_some();
        if !self.has_control() || self.dialog_open() {
            if had_composition {
                cx.notify();
            }
            return;
        }
        if !text.is_empty() {
            self.send(json!({ "type": "text", "text": text }));
        }
        if had_composition || !text.is_empty() {
            cx.notify();
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        _: Option<std::ops::Range<usize>>,
        text: &str,
        _: Option<std::ops::Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.composing = (!text.is_empty()).then(|| text.to_owned());
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        _: std::ops::Range<usize>,
        _: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        Some(Bounds::new(
            point(
                self.stage.origin.x + self.caret.x,
                self.stage.origin.y + self.caret.y,
            ),
            size(px(1.), px(18.)),
        ))
    }

    fn character_index_for_point(
        &mut self,
        _: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        None
    }
}

impl Render for BrowserView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::installed(cx).clone();
        let root = div()
            .id("browser-tab")
            .size_full()
            .flex()
            .flex_col()
            .min_h_0();
        let connected = self.recorded || is_connected(cx);
        let blocked = if !connected {
            Some(("browser-offline", strings::NOT_CONNECTED))
        } else if !self.has_server_browser(cx) {
            Some(("browser-unavailable", strings::UNAVAILABLE))
        } else if !self.is_allowed(cx) {
            Some(("browser-denied", strings::NO_PERMISSION))
        } else {
            None
        };
        if let Some((id, words)) = blocked {
            return root.child(message(id, words, &theme));
        }
        self.fill_fields(window, cx);
        let session = self.current();
        if session.is_some_and(|session| !session.on_server) {
            return root.child(message("browser-desktop", strings::DESKTOP_TAB, &theme));
        }
        let nav = session
            .map(|session| session.nav.clone())
            .unwrap_or_default();
        let has_tab = session.is_some();
        let loading = matches!(nav, Nav::Loading { .. });
        let over = match &nav {
            Nav::Idle => Some(self.render_empty(&theme, cx)),
            Nav::Failed { .. } => Some(self.render_failed(&nav, &theme, cx)),
            _ => None,
        };
        root.child(self.render_address_bar(&theme, window, cx))
            .child(
                div()
                    .h(px(2.))
                    .flex_none()
                    .when(loading, |bar| bar.bg(theme.colors.primary)),
            )
            .children(self.render_notices(&theme, cx))
            .when(has_tab, |root| {
                root.child(self.render_control_bar(&theme, cx))
                    .children(self.render_device_toolbar(&theme, cx))
            })
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .when(has_tab, |body| body.child(self.render_stage(&theme, cx)))
                    .children(over.map(|over| {
                        div()
                            .absolute()
                            .inset_0()
                            .occlude()
                            .bg(theme.colors.background)
                            .child(over)
                    })),
            )
    }
}
