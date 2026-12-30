//! DevTools sessions over one connection to a browser.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use futures::FutureExt as _;
use futures::future::BoxFuture;
use serde_json::{Value, json};
use tokio::sync::{oneshot, watch};

use super::{CLOSED, js_error, lock, prefixed};
use crate::html_render::headless_chrome::devtools::{DevTools, Heard, Refusal};
use crate::pdf_document_navigation::CdpSession;
use crate::preview::server_browser::BrowserCdpSession;
use crate::preview::server_browser_page::Error;

type Handler = Arc<dyn Fn(&str, &Value) + Send + Sync>;
type Listener = Arc<dyn Fn(Value) + Send + Sync>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum CallError {
    Protocol { method: String, message: String },
    Closed,
}

impl CallError {
    pub(super) fn message(&self) -> String {
        match self {
            Self::Protocol { method, message } => format!("Protocol error ({method}): {message}"),
            Self::Closed => CLOSED.to_owned(),
        }
    }
}

impl From<CallError> for Error {
    fn from(error: CallError) -> Self {
        js_error(error.message())
    }
}

struct Connection {
    devtools: DevTools,
    /// The browser's own session is under the empty id.
    sessions: Mutex<HashMap<String, Arc<Session>>>,
}

pub struct Session {
    /// Empty for the browser's own session.
    id: String,
    /// The session this one was attached through.
    parent: Option<Arc<Session>>,
    connection: Arc<Connection>,
    handler: Mutex<Option<Handler>>,
    listeners: Mutex<Vec<(String, Listener)>>,
    closed: watch::Sender<bool>,
}

/// Holds no reference to the channel's value, so it can wait in any task.
pub(super) async fn until_true(mut flag: watch::Receiver<bool>) {
    let _ = flag.wait_for(|set| *set).await;
}

impl Session {
    /// The browser's own session.
    pub(super) fn root(devtools: DevTools) -> Arc<Self> {
        let connection = Arc::new(Connection {
            devtools: devtools.clone(),
            sessions: Mutex::default(),
        });
        let root = connection.add(String::new(), None);
        devtools.listen(Arc::new(move |heard: Heard<'_>| match heard {
            Heard::Event {
                session_id,
                method,
                params,
            } => connection.receive(session_id.unwrap_or_default(), method, params),
            Heard::Disconnected => connection.disconnected(),
        }));
        root
    }

    pub(super) fn id(&self) -> &str {
        &self.id
    }

    pub(super) fn is(self: &Arc<Self>, other: &Arc<Self>) -> bool {
        Arc::ptr_eq(self, other)
    }

    pub(super) fn is_closed(&self) -> bool {
        *self.closed.borrow()
    }

    pub(super) fn closed(&self) -> watch::Receiver<bool> {
        self.closed.subscribe()
    }

    /// The session a `Target.attachToTarget` answer or a `Target.attachedToTarget` event names.
    pub(super) fn child(&self, session_id: &str) -> Option<Arc<Self>> {
        lock(&self.connection.sessions).get(session_id).cloned()
    }

    /// Hears every event of the session, in order, on the reading task. The browser half of this
    /// module follows its targets this way; `on` is for the callers of `CDPSession`.
    pub(super) fn handle(&self, handler: impl Fn(&str, &Value) + Send + Sync + 'static) {
        *lock(&self.handler) = Some(Arc::new(handler));
    }

    /// Runs `answer` on the reading task, before anything the browser sent after the reply.
    pub(super) fn call_then(
        &self,
        method: &str,
        params: Value,
        answer: impl FnOnce(Result<Value, CallError>) + Send + 'static,
    ) {
        if self.is_closed() {
            answer(Err(CallError::Closed));
            return;
        }
        let session_id = (!self.id.is_empty()).then_some(self.id.as_str());
        let called = method.to_owned();
        self.connection
            .devtools
            .request(method, params, session_id, move |reply| {
                answer(reply.map_err(|refusal| match refusal {
                    Refusal::Protocol(message) => CallError::Protocol {
                        method: called,
                        message,
                    },
                    Refusal::Disconnected(_) => CallError::Closed,
                }));
            });
    }

    /// The command goes out before this returns.
    pub(super) fn call(
        &self,
        method: &str,
        params: Value,
    ) -> BoxFuture<'static, Result<Value, CallError>> {
        let (reply, replied) = oneshot::channel();
        let closed = until_true(self.closed.subscribe());
        self.call_then(method, params, move |answer| {
            let _ = reply.send(answer);
        });
        async move {
            // Chrome never answers for a session that is gone.
            tokio::select! {
                biased;
                answer = replied => answer.unwrap_or(Err(CallError::Closed)),
                () = closed => Err(CallError::Closed),
            }
        }
        .boxed()
    }

    /// Sends without waiting for an answer.
    pub(super) fn post(&self, method: &str, params: Value) {
        self.call_then(method, params, |_| {});
    }

    fn dispatch(&self, method: &str, params: Value) {
        let handler = lock(&self.handler).clone();
        if let Some(handler) = handler {
            handler(method, &params);
        }
        let listeners: Vec<Listener> = lock(&self.listeners)
            .iter()
            .filter(|(event, _)| event == method)
            .map(|(_, listener)| Arc::clone(listener))
            .collect();
        for listener in listeners {
            listener(params.clone());
        }
    }

    fn close(&self) {
        if !self.closed.send_replace(true) {
            self.dispatch("close", Value::Null);
            lock(&self.handler).take();
            lock(&self.listeners).clear();
        }
    }
}

impl Connection {
    fn add(self: &Arc<Self>, id: String, parent: Option<Arc<Session>>) -> Arc<Session> {
        let session = Arc::new(Session {
            id: id.clone(),
            parent,
            connection: Arc::clone(self),
            handler: Mutex::default(),
            listeners: Mutex::default(),
            closed: watch::Sender::new(false),
        });
        lock(&self.sessions).insert(id, Arc::clone(&session));
        session
    }

    fn receive(self: &Arc<Self>, session_id: &str, method: &str, params: Value) {
        let session = lock(&self.sessions).get(session_id).cloned();
        let Some(session) = session else {
            return;
        };
        let target_session = || params["sessionId"].as_str().map(str::to_owned);
        let mut detached = None;
        match method {
            "Target.attachedToTarget" => {
                if let Some(id) = target_session() {
                    self.add(id, Some(Arc::clone(&session)));
                }
            }
            "Target.detachedFromTarget" => detached = target_session(),
            _ => {}
        }
        session.dispatch(method, params);
        if let Some(id) = detached {
            self.remove(&id);
        }
    }

    /// Ends a session and those attached through it.
    fn remove(&self, id: &str) {
        let removed = {
            let mut sessions = lock(&self.sessions);
            let mut removed: Vec<Arc<Session>> = sessions.remove(id).into_iter().collect();
            let mut at = 0;
            while let Some(parent) = removed.get(at).cloned() {
                let children: Vec<String> = sessions
                    .values()
                    .filter(|session| {
                        let of = session.parent.as_ref();
                        of.is_some_and(|of| Arc::ptr_eq(of, &parent))
                    })
                    .map(|session| session.id.clone())
                    .collect();
                removed.extend(children.iter().filter_map(|child| sessions.remove(child)));
                at += 1;
            }
            removed
        };
        for session in removed {
            session.close();
        }
    }

    fn disconnected(&self) {
        let sessions = std::mem::take(&mut *lock(&self.sessions));
        for session in sessions.into_values() {
            session.close();
        }
    }
}

/// The session as `CDPSession` gives it out, with Playwright's error texts.
impl CdpSession for Session {
    fn send<'a>(
        &'a self,
        method: &'a str,
        params: Value,
    ) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send + 'a>> {
        let params = if params.is_null() { json!({}) } else { params };
        let answer = self.call(method, params);
        async move {
            answer
                .await
                .map_err(|error| format!("cdpSession.send: {}", error.message()))
        }
        .boxed()
    }

    fn on(&self, event: &str, listener: Box<dyn Fn(Value) + Send + Sync + 'static>) {
        lock(&self.listeners).push((event.to_owned(), Arc::from(listener)));
    }
}

impl BrowserCdpSession for Session {
    fn detach(&self) -> BoxFuture<'static, Result<(), Error>> {
        let detached = self.parent.as_ref().map(|parent| {
            self.post("Runtime.runIfWaitingForDebugger", json!({}));
            parent.call(
                "Target.detachFromTarget",
                json!({ "sessionId": self.id.clone() }),
            )
        });
        async move {
            match detached {
                Some(detached) => detached
                    .await
                    .map(|_| ())
                    .map_err(|error| prefixed("cdpSession.detach", error.into())),
                None => Ok(()),
            }
        }
        .boxed()
    }
}
