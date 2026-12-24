#![cfg(test)]
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

//! The fake Muse SDK host of `status.test.ts` and `driver.test.ts`.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use futures::FutureExt;
use futures::future::BoxFuture;
use serde_json::{Value, json};
use tokio::sync::watch;

use super::server_adapter::{
    CreateMuseHostFn, MuseCommandOptions, MuseHost, MuseNotificationHandler, MuseProcessExit,
    MuseProtocolErrorHandler, MuseRpcFuture, MuseServerRequestHandler,
};

pub struct NativeHost {
    catalog: Value,
    pub requests: Mutex<Vec<(String, Value)>>,
    pub commands: AtomicUsize,
    pub closes: AtomicUsize,
    notify: Mutex<Option<MuseNotificationHandler>>,
    closed: watch::Sender<bool>,
}

fn session_answer(session_id: &str) -> Value {
    json!({
        "session": {
            "sessionId": session_id,
            "modelId": "muse-wonder-1.0",
            "activeTurnId": null,
        },
        "history": { "items": [] },
    })
}

impl NativeHost {
    pub fn new(catalog: Value) -> Arc<Self> {
        Arc::new(Self {
            catalog,
            requests: Mutex::default(),
            commands: AtomicUsize::new(0),
            closes: AtomicUsize::new(0),
            notify: Mutex::default(),
            closed: watch::Sender::new(false),
        })
    }

    pub fn emit(&self, method: &str, params: Value) {
        let notify = self.notify.lock().unwrap();
        notify.as_ref().unwrap()(method.to_owned(), params);
    }
}

fn answer(value: Value) -> MuseRpcFuture {
    std::future::ready(Ok(value)).boxed()
}

async fn wait_closed(mut closed: watch::Receiver<bool>) {
    let _ = closed.wait_for(|closed| *closed).await;
}

impl MuseHost for NativeHost {
    fn mint_command_id(&self) -> String {
        "command".to_owned()
    }

    fn command(&self, _method: &str, params: Value, _options: MuseCommandOptions) -> MuseRpcFuture {
        self.commands.fetch_add(1, Ordering::SeqCst);
        answer(session_answer(
            params["sessionId"].as_str().unwrap_or("command"),
        ))
    }

    fn request(&self, method: &str, params: Value) -> MuseRpcFuture {
        let mut requests = self.requests.lock().unwrap();
        requests.push((method.to_owned(), params));
        answer(if method.starts_with("session/") {
            session_answer("command")
        } else if method == "model/list" {
            self.catalog.clone()
        } else {
            json!({})
        })
    }

    fn on_notification(&self, handler: MuseNotificationHandler) {
        *self.notify.lock().unwrap() = Some(handler);
    }

    fn on_protocol_error(&self, _handler: MuseProtocolErrorHandler) {}

    fn on_server_request(&self, _handler: MuseServerRequestHandler) {}

    fn closed(&self) -> BoxFuture<'static, ()> {
        wait_closed(self.closed.subscribe()).boxed()
    }

    fn granted_capabilities(&self) -> Vec<String> {
        Vec::new()
    }

    fn exited(&self) -> BoxFuture<'static, MuseProcessExit> {
        let closed = self.closed.subscribe();
        async move {
            wait_closed(closed).await;
            MuseProcessExit {
                code: Some(0),
                signal: None,
            }
        }
        .boxed()
    }

    fn stderr_tail(&self) -> Vec<String> {
        Vec::new()
    }

    fn close(&self) -> BoxFuture<'static, Result<(), String>> {
        self.closes.fetch_add(1, Ordering::SeqCst);
        self.closed.send_replace(true);
        std::future::ready(Ok(())).boxed()
    }
}

/// A `createHost` whose every call makes a host with `catalog`, and the hosts it made.
pub fn recording_hosts(catalog: Value) -> (CreateMuseHostFn, Arc<Mutex<Vec<Arc<NativeHost>>>>) {
    let hosts: Arc<Mutex<Vec<Arc<NativeHost>>>> = Arc::default();
    let made = Arc::clone(&hosts);
    let create: CreateMuseHostFn = Arc::new(move |_, _| {
        let host = NativeHost::new(catalog.clone());
        made.lock().unwrap().push(Arc::clone(&host));
        std::future::ready(Ok(host as Arc<dyn MuseHost>)).boxed()
    });
    (create, hosts)
}
