//! A page's frames, script contexts and requests, kept up to date from the events of its sessions.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::Value;
use tokio::sync::OnceCell;

use super::connection::Session;
use super::next_id;
use super::page::DialogHandle;
use crate::preview::server_browser::{
    Frame, PageConsoleMessage, PageEvent, PageRequest, PageResponse, Size,
};
use crate::preview::server_browser_page::Error;

#[derive(Debug)]
pub(super) struct FrameHandle {
    pub(super) id: usize,
    pub(super) cdp_id: String,
    detached: AtomicBool,
}

impl FrameHandle {
    pub(super) fn new(cdp_id: &str) -> Arc<Self> {
        Arc::new(Self {
            id: next_id(),
            cdp_id: cdp_id.to_owned(),
            detached: AtomicBool::new(false),
        })
    }
}

impl Frame for FrameHandle {
    fn id(&self) -> usize {
        self.id
    }

    fn is_detached(&self) -> bool {
        self.detached.load(Ordering::SeqCst)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WorldName {
    /// The page's own scripts run here.
    Main,
    /// Has Playwright's script, out of the page's reach.
    Utility,
}

/// `FrameExecutionContext`.
#[derive(Clone)]
pub(super) struct World {
    pub(super) session: Arc<Session>,
    pub(super) context_id: i64,
    /// The object id of the page-side helper, once `script` has made it.
    pub(super) helper: Arc<OnceCell<String>>,
}

impl World {
    fn key(&self) -> (String, i64) {
        (self.session.id().to_owned(), self.context_id)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Document {
    pub(super) id: Option<String>,
    request: Option<usize>,
}

/// `InternalNavigation`.
#[derive(Debug, Clone)]
pub(super) struct Navigation {
    /// The frame handle's id.
    pub(super) frame: usize,
    /// `None` when the document stays.
    pub(super) new_document: Option<Document>,
    pub(super) url: String,
    pub(super) error: Option<String>,
}

pub(super) struct FrameData {
    pub(super) handle: Arc<FrameHandle>,
    pub(super) parent: Option<String>,
    pub(super) children: Vec<String>,
    pub(super) url: String,
    /// The number in the frame's aria refs; 0 has none.
    pub(super) seq: u64,
    pub(super) loaded: bool,
    pub(super) content_loaded: bool,
    pending: Option<Document>,
    main: Option<World>,
    utility: Option<World>,
}

impl FrameData {
    fn new(cdp_id: &str, parent: Option<&str>, seq: u64) -> Self {
        Self {
            handle: FrameHandle::new(cdp_id),
            parent: parent.map(str::to_owned),
            children: Vec::new(),
            url: String::new(),
            seq,
            loaded: false,
            content_loaded: false,
            pending: None,
            main: None,
            utility: None,
        }
    }

    pub(super) fn world(&self, name: WorldName) -> Option<&World> {
        match name {
            WorldName::Main => self.main.as_ref(),
            WorldName::Utility => self.utility.as_ref(),
        }
    }

    fn world_mut(&mut self, name: WorldName) -> &mut Option<World> {
        match name {
            WorldName::Main => &mut self.main,
            WorldName::Utility => &mut self.utility,
        }
    }
}

/// `FrameSession`: the page's own, or that of a frame in another process.
pub(super) struct FrameSession {
    pub(super) session: Arc<Session>,
    /// The key of the session it was attached through.
    parent: Option<String>,
    /// The frame has come back into its parent's process.
    pub(super) swapped_in: bool,
    /// The frame tree has been read; events before it are in the tree already.
    pub(super) ready: bool,
    pub(super) hears_lifecycle: bool,
    /// Targets attached before the frame tree was read.
    pub(super) buffered: Vec<Value>,
}

impl FrameSession {
    pub(super) fn new(session: &Arc<Session>, parent: Option<&str>) -> Self {
        Self {
            session: Arc::clone(session),
            parent: parent.map(str::to_owned),
            swapped_in: false,
            ready: false,
            hears_lifecycle: false,
            buffered: Vec::new(),
        }
    }
}

struct RequestData {
    request: PageRequest,
    frame: String,
    document: Option<String>,
    status: Option<u16>,
    favicon: bool,
}

/// What a page tells its listeners once its state is unlocked.
pub(super) enum Told {
    Event(PageEvent),
    FrameDetached,
}

pub(super) struct PageState {
    /// By Chrome's frame id. The main frame's is the page's target id.
    pub(super) frames: HashMap<String, FrameData>,
    pub(super) main: String,
    next_seq: u64,
    pub(super) sessions: HashMap<String, FrameSession>,
    contexts: HashMap<(String, i64), (String, Option<WorldName>)>,
    requests: HashMap<String, RequestData>,
    /// Whether the main frame was asked to navigate since the action began, by action.
    pub(super) barriers: HashMap<usize, bool>,
    pub(super) navigations: tokio::sync::broadcast::Sender<Navigation>,
    pub(super) told: Vec<Told>,
    /// Why nothing works any more: closed or crashed.
    pub(super) gone: Option<Error>,
    /// `None` when the page keeps the size its window gives it.
    pub(super) viewport: Option<Size>,
    /// `None` is no override.
    pub(super) color_scheme: Option<&'static str>,
    pub(super) window_id: Option<i64>,
    pub(super) dialogs: Vec<Arc<DialogHandle>>,
    /// Features of `window.open` calls whose page has not come yet.
    pub(super) popup_features: VecDeque<Vec<String>>,
    /// Scripts for every new document of every frame.
    pub(super) init_scripts: Vec<String>,
    /// By the private name Chrome reports.
    pub(super) bindings: HashMap<String, Arc<dyn Fn() + Send + Sync>>,
    /// Commands and events the page's initialization still waits for.
    pub(super) steps: usize,
    pub(super) awaits_navigation: bool,
    pub(super) initialized: bool,
    /// Console messages from before the page was given out.
    pub(super) early: Vec<PageEvent>,
}

impl PageState {
    pub(super) fn new(main: &str, viewport: Option<Size>) -> Self {
        let mut state = Self {
            frames: HashMap::new(),
            main: main.to_owned(),
            next_seq: 0,
            sessions: HashMap::new(),
            contexts: HashMap::new(),
            requests: HashMap::new(),
            barriers: HashMap::new(),
            navigations: tokio::sync::broadcast::Sender::new(256),
            told: Vec::new(),
            gone: None,
            viewport,
            color_scheme: Some("light"),
            window_id: None,
            dialogs: Vec::new(),
            popup_features: VecDeque::new(),
            init_scripts: Vec::new(),
            bindings: HashMap::new(),
            // The first navigation, which every page starts by waiting for.
            steps: 1,
            awaits_navigation: true,
            initialized: false,
            early: Vec::new(),
        };
        let seq = state.take_seq();
        state
            .frames
            .insert(main.to_owned(), FrameData::new(main, None, seq));
        state
    }

    fn take_seq(&mut self) -> u64 {
        let seq = self.next_seq;
        self.next_seq += 1;
        seq
    }

    pub(super) fn main_frame(&self) -> Option<&FrameData> {
        self.frames.get(&self.main)
    }

    /// `page.frames()`: each before its children.
    pub(super) fn ordered_frames(&self) -> Vec<Arc<FrameHandle>> {
        let mut ordered = Vec::new();
        let mut open = vec![self.main.clone()];
        while let Some(id) = open.pop() {
            if let Some(frame) = self.frames.get(&id) {
                ordered.push(Arc::clone(&frame.handle));
                open.extend(frame.children.iter().rev().cloned());
            }
        }
        ordered
    }

    pub(super) fn frame(&self, handle: &FrameHandle) -> Option<&FrameData> {
        let frame = self.frames.get(&handle.cdp_id);
        frame.filter(|frame| frame.handle.id == handle.id)
    }

    /// The key of the session that `frame` runs in: its own or that of an ancestor.
    pub(super) fn owner_of(&self, frame: &str) -> Option<String> {
        let mut id = frame.to_owned();
        loop {
            if self.sessions.contains_key(&id) {
                return Some(id);
            }
            id = self.frames.get(&id)?.parent.clone()?;
        }
    }

    pub(super) fn session_of(&self, frame: &str) -> Option<Arc<Session>> {
        let owner = self.owner_of(frame)?;
        let owner = self.sessions.get(&owner)?;
        Some(Arc::clone(&owner.session))
    }

    /// Forgets a session and those attached through it.
    pub(super) fn remove_session(&mut self, key: &str) {
        if let Some(removed) = self.sessions.remove(key) {
            self.contexts_cleared(removed.session.id(), None);
        }
        let attached: Vec<String> = self
            .sessions
            .iter()
            .filter(|(_, session)| session.parent.as_deref() == Some(key))
            .map(|(key, _)| key.clone())
            .collect();
        for key in attached {
            self.remove_session(&key);
        }
    }

    /// An event of session `key` about a frame that has moved to another session.
    fn is_stale(&self, key: &str, frame: &str) -> bool {
        if !self.frames.contains_key(frame) {
            return true;
        }
        self.owner_of(frame).is_some_and(|owner| {
            owner != key
                && self
                    .sessions
                    .get(&owner)
                    .is_some_and(|session| !session.swapped_in)
        })
    }

    pub(super) fn frame_attached(&mut self, key: &str, id: &str, parent: Option<&str>) {
        if id != key
            && let Some(own) = self.sessions.get_mut(id)
        {
            own.swapped_in = true;
            self.remove_children(id);
            return;
        }
        self.add_frame(id, parent);
    }

    pub(super) fn add_frame(&mut self, id: &str, parent: Option<&str>) {
        let Some(parent) = parent else {
            return;
        };
        if self.frames.contains_key(id) || !self.frames.contains_key(parent) {
            return;
        }
        let seq = self.take_seq();
        self.frames
            .insert(id.to_owned(), FrameData::new(id, Some(parent), seq));
        if let Some(parent) = self.frames.get_mut(parent) {
            parent.children.push(id.to_owned());
        }
    }

    pub(super) fn remove_children(&mut self, id: &str) {
        let children = self.frames.get(id).map(|frame| frame.children.clone());
        for child in children.unwrap_or_default() {
            self.remove_frame(&child);
        }
    }

    pub(super) fn remove_frame(&mut self, id: &str) {
        self.remove_children(id);
        if id == self.main {
            return;
        }
        let Some(frame) = self.frames.remove(id) else {
            return;
        };
        frame.handle.detached.store(true, Ordering::SeqCst);
        self.contexts.retain(|_, (of, _)| of != id);
        if let Some(parent) = frame.parent.and_then(|parent| self.frames.get_mut(&parent)) {
            parent.children.retain(|child| child != id);
        }
        self.told.push(Told::FrameDetached);
    }

    pub(super) fn frame_detached(&mut self, id: &str, reason: &str) {
        if self.sessions.contains_key(id) {
            return;
        }
        if reason == "swap" {
            self.remove_children(id);
        } else {
            self.remove_frame(id);
        }
    }

    fn navigated(&mut self, navigation: Navigation) {
        let main = self.main_frame().map(|main| main.handle.id);
        if main == Some(navigation.frame) {
            for requested in self.barriers.values_mut() {
                *requested = false;
            }
        }
        // Nobody waiting is fine.
        let _ = self.navigations.send(navigation);
    }

    /// `frameCommittedNewDocumentNavigation`.
    pub(super) fn committed(&mut self, key: &str, payload: &Value, initial: bool) {
        let id = payload["id"].as_str().unwrap_or_default();
        if self.is_stale(key, id) {
            return;
        }
        self.remove_children(id);
        let is_main = id == self.main;
        let document_id = payload["loaderId"].as_str().map(str::to_owned);
        let Some(frame) = self.frames.get_mut(id) else {
            return;
        };
        let url = format!(
            "{}{}",
            payload["url"].as_str().unwrap_or_default(),
            payload["urlFragment"].as_str().unwrap_or_default()
        );
        let previous = std::mem::replace(&mut frame.url, url.clone());
        let mut document = Document {
            id: document_id.clone(),
            request: None,
        };
        let mut kept = None;
        match frame.pending.take() {
            Some(pending) if pending.id.is_none() || pending.id == document_id => {
                document.request = pending.request;
            }
            pending => kept = pending,
        }
        frame.pending = kept;
        frame.loaded = false;
        frame.content_loaded = false;
        let handle = Arc::clone(&frame.handle);
        self.navigated(Navigation {
            frame: handle.id,
            new_document: Some(document),
            url,
            error: None,
        });
        if initial {
            return;
        }
        if is_main && !previous.is_empty() && previous != "about:blank" {
            let seq = self.take_seq();
            if let Some(frame) = self.frames.get_mut(id) {
                frame.seq = seq;
            }
        }
        self.told
            .push(Told::Event(PageEvent::FrameNavigated(handle)));
    }

    pub(super) fn committed_same_document(&mut self, key: &str, id: &str, url: &str) {
        if self.is_stale(key, id) {
            return;
        }
        let Some(frame) = self.frames.get_mut(id) else {
            return;
        };
        let requested_only = |pending: &Document| pending.id.is_none() && pending.request.is_none();
        if frame.pending.as_ref().is_some_and(requested_only) {
            frame.pending = None;
        }
        url.clone_into(&mut frame.url);
        let handle = Arc::clone(&frame.handle);
        self.navigated(Navigation {
            frame: handle.id,
            new_document: None,
            url: url.to_owned(),
            error: None,
        });
        self.told
            .push(Told::Event(PageEvent::FrameNavigated(handle)));
    }

    pub(super) fn requested_navigation(&mut self, key: &str, id: &str) {
        if self.is_stale(key, id) {
            return;
        }
        if id == self.main {
            for requested in self.barriers.values_mut() {
                *requested = true;
            }
        }
        if let Some(frame) = self.frames.get_mut(id)
            && frame
                .pending
                .as_ref()
                .is_none_or(|pending| pending.id.is_some())
        {
            frame.pending = Some(Document {
                id: None,
                request: None,
            });
        }
    }

    /// `frameAbortedNavigation`.
    pub(super) fn aborted(&mut self, id: &str, error: &str, document: Option<&str>) {
        let Some(frame) = self.frames.get_mut(id) else {
            return;
        };
        let of_document =
            |pending: &Document| document.is_none() || pending.id.as_deref() == document;
        if !frame.pending.as_ref().is_some_and(of_document) {
            return;
        }
        let navigation = Navigation {
            frame: frame.handle.id,
            new_document: frame.pending.take(),
            url: frame.url.clone(),
            error: Some(error.to_owned()),
        };
        self.navigated(navigation);
    }

    pub(super) fn lifecycle(&mut self, key: &str, id: &str, name: &str) {
        if self.is_stale(key, id) {
            return;
        }
        let is_main = id == self.main;
        let Some(frame) = self.frames.get_mut(id) else {
            return;
        };
        match name {
            "load" if !frame.loaded => {
                frame.loaded = true;
                if is_main {
                    self.told.push(Told::Event(PageEvent::Load));
                }
            }
            "DOMContentLoaded" => frame.content_loaded = true,
            _ => {}
        }
    }

    /// `utility` is the name Playwright's world has in this page.
    pub(super) fn context_created(&mut self, key: &str, context: &Value, utility: &str) {
        let data = &context["auxData"];
        let id = data["frameId"].as_str().unwrap_or_default();
        let (Some(context_id), Some(own)) = (context["id"].as_i64(), self.sessions.get(key)) else {
            return;
        };
        let session = Arc::clone(&own.session);
        if self.is_stale(key, id) {
            return;
        }
        let name = if data["isDefault"] == true {
            Some(WorldName::Main)
        } else if context["name"] == utility {
            Some(WorldName::Utility)
        } else {
            None
        };
        let world = World {
            session,
            context_id,
            helper: Arc::default(),
        };
        self.contexts.insert(world.key(), (id.to_owned(), name));
        if let (Some(name), Some(frame)) = (name, self.frames.get_mut(id)) {
            *frame.world_mut(name) = Some(world);
        }
    }

    pub(super) fn context_destroyed(&mut self, session_id: &str, context_id: i64) {
        let key = (session_id.to_owned(), context_id);
        let Some((id, name)) = self.contexts.remove(&key) else {
            return;
        };
        if let (Some(name), Some(frame)) = (name, self.frames.get_mut(&id)) {
            let world = frame.world_mut(name);
            if world.as_ref().is_some_and(|world| world.key() == key) {
                *world = None;
            }
        }
    }

    /// Of one frame when `frame` is given.
    pub(super) fn contexts_cleared(&mut self, session_id: &str, frame: Option<&str>) {
        let cleared: Vec<i64> = self
            .contexts
            .iter()
            .filter(|((session, _), (of, _))| {
                session == session_id && frame.is_none_or(|frame| of == frame)
            })
            .map(|((_, context), _)| *context)
            .collect();
        for context in cleared {
            self.context_destroyed(session_id, context);
        }
    }

    pub(super) fn has_context(&self, session_id: &str, context_id: i64) -> bool {
        self.contexts
            .contains_key(&(session_id.to_owned(), context_id))
    }

    pub(super) fn console(&mut self, message: PageConsoleMessage) {
        self.told.push(Told::Event(PageEvent::Console(message)));
    }

    /// `worker_frame` is the frame whose worker reports the request.
    pub(super) fn network(&mut self, method: &str, params: &Value, worker_frame: Option<&str>) {
        let id = params["requestId"].as_str().unwrap_or_default();
        match method {
            "Network.requestWillBeSent" => self.request_started(id, params, worker_frame),
            "Network.responseReceived" => {
                if let Some(data) = self.requests.get_mut(id) {
                    let status = status_of(&params["response"]);
                    data.status = Some(status);
                    let told = response_of(data, status);
                    self.told.extend(told);
                }
            }
            "Network.loadingFinished" => {
                self.requests.remove(id);
            }
            "Network.loadingFailed" => {
                let failed = self.requests.remove(id);
                let Some(mut data) = failed.filter(|data| data.status != Some(204)) else {
                    return;
                };
                let texts = [&params["errorText"], &params["blockedReason"]];
                let mut texts = texts.iter().filter_map(|text| text.as_str());
                let failure = texts.find(|text| !text.is_empty()).unwrap_or_default();
                self.request_failed(&data, failure, params["canceled"] == true);
                if !data.favicon {
                    data.request.failure = Some(failure.to_owned());
                    self.told
                        .push(Told::Event(PageEvent::RequestFailed(data.request)));
                }
            }
            _ => {}
        }
    }

    fn request_failed(&mut self, data: &RequestData, failure: &str, canceled: bool) {
        let pending = self.frames.get(&data.frame).and_then(|frame| {
            let pending = frame.pending.as_ref()?;
            (pending.request == Some(data.request.id)).then(|| pending.id.clone())
        });
        let Some(document) = pending else {
            return;
        };
        let suffix = if canceled {
            "; maybe frame was detached?"
        } else {
            ""
        };
        self.aborted(
            &data.frame,
            &format!("{failure}{suffix}"),
            document.as_deref(),
        );
    }

    fn request_started(&mut self, id: &str, params: &Value, worker_frame: Option<&str>) {
        let request = &params["request"];
        let url = request["url"].as_str().unwrap_or_default();
        if url.starts_with("data:") {
            return;
        }
        let mut redirected_from = None;
        let mut favicon = url.ends_with("/favicon.ico");
        if params["redirectResponse"].is_object()
            && let Some(from) = self.requests.remove(id)
        {
            redirected_from = Some(from.request.id);
            favicon |= from.favicon;
            let status = status_of(&params["redirectResponse"]);
            self.told.extend(response_of(&from, status));
        }
        let frame = params["frameId"].as_str().or(worker_frame);
        let Some(frame) = frame.and_then(|frame| self.frames.get_mut(frame)) else {
            return;
        };
        let loader = params["loaderId"].as_str();
        let is_navigation = loader == Some(id) && params["type"] == "Document";
        let started = PageRequest {
            id: next_id(),
            url: url.to_owned(),
            method: request["method"].as_str().unwrap_or_default().to_owned(),
            is_navigation_request: is_navigation,
            frame: Some(frame.handle.id),
            redirected_from,
            failure: None,
        };
        let data = RequestData {
            frame: frame.handle.cdp_id.clone(),
            document: is_navigation.then(|| id.to_owned()),
            status: None,
            favicon,
            request: started.clone(),
        };
        if data.document.is_some() {
            frame.pending = Some(Document {
                id: data.document.clone(),
                request: Some(started.id),
            });
        }
        if !data.favicon {
            self.told.push(Told::Event(PageEvent::Request(started)));
        }
        self.requests.insert(id.to_owned(), data);
    }
}

fn status_of(response: &Value) -> u16 {
    let status = response["status"].as_u64();
    status
        .and_then(|status| u16::try_from(status).ok())
        .unwrap_or_default()
}

fn response_of(data: &RequestData, status: u16) -> Option<Told> {
    let response = PageResponse {
        url: data.request.url.clone(),
        method: data.request.method.clone(),
        status,
    };
    (!data.favicon).then(|| Told::Event(PageEvent::Response(response)))
}

/// `renderPreview`: a console argument as text.
pub(super) fn preview_of(object: &Value) -> String {
    let text = |value: &Value| match value {
        Value::String(text) => text.clone(),
        value => value.to_string(),
    };
    if object["type"] == "undefined" {
        return "undefined".to_owned();
    }
    if let Some(value) = object.get("value") {
        return text(value);
    }
    if let Some(value) = object["unserializableValue"].as_str() {
        return value.to_owned();
    }
    let properties = object["preview"]["properties"].as_array();
    let description = object["description"].as_str().unwrap_or_default();
    let Some(properties) = properties else {
        return description.to_owned();
    };
    let named = properties
        .iter()
        .map(|property| (text(&property["name"]), text(&property["value"])));
    if description == "Object" {
        let tokens: Vec<String> = named
            .map(|(name, value)| format!("{name}: {value}"))
            .collect();
        return format!("{{{}}}", tokens.join(", "));
    }
    if object["subtype"] != "array" {
        return description.to_owned();
    }
    let mut entries: Vec<(usize, String)> = named
        .filter_map(|(name, value)| Some((name.parse().ok()?, value)))
        .collect();
    entries.sort_by_key(|(index, _)| *index);
    let mut tokens = Vec::new();
    let mut next = 0;
    for (index, value) in entries {
        match index.saturating_sub(next) {
            0 => {}
            1 => tokens.push("empty".to_owned()),
            missing => tokens.push(format!("empty x {missing}")),
        }
        tokens.push(value);
        next = index + 1;
    }
    format!("[{}]", tokens.join(", "))
}
