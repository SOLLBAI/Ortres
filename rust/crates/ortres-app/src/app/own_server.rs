//! The app's own server as the window knows it: starting, ready or failed.

use std::sync::Arc;

use gpui_kit::*;
use ortres_client::connection::ConnectionStatus;
use tokio::sync::Notify;

use super::local_server::{LocalServer, Plan, Status};
use crate::live::{self, Live};

pub const STARTING: &str = "Connecting…";
pub const FAILED: &str = "Ortres could not start";
pub const RETRY: &str = "Retry";

pub struct OwnServer {
    plan: Plan,
    server: Option<LocalServer>,
    status: Status,
    /// The address and token the app is connected with.
    session: Option<(String, String)>,
    changed: Arc<Notify>,
}

impl Global for OwnServer {}

/// What stands where the screens would be, while there is no server to show.
pub enum Waiting {
    Starting(SharedString),
    Failed(SharedString),
}

fn launch(plan: &Plan, changed: &Arc<Notify>) -> (Option<LocalServer>, Status) {
    let notify = Arc::clone(changed);
    match LocalServer::start(plan, move || notify.notify_one()) {
        Ok(server) => (Some(server), Status::Starting),
        Err(error) => (None, Status::Failed(error.to_string())),
    }
}

/// Starts the server of `plan` and connects [`Live`] to it once it is ready.
pub fn start(plan: Plan, cx: &mut App) {
    let changed = Arc::new(Notify::new());
    let (server, status) = launch(&plan, &changed);
    cx.set_global(OwnServer {
        plan,
        server,
        status,
        session: None,
        changed: Arc::clone(&changed),
    });
    cx.spawn(async move |cx| {
        loop {
            changed.notified().await;
            cx.update(refresh);
        }
    })
    .detach();
    cx.observe_global::<Live>(renew).detach();
    // Waits for the server to stop, so the next start finds the data folder free.
    cx.on_app_quit(|cx| {
        let server = cx.update_global::<OwnServer, _>(|own, _| own.server.take());
        drop(server);
        async {}
    })
    .detach();
}

fn refresh(cx: &mut App) {
    cx.update_global::<OwnServer, _>(|own, cx| {
        let Some(status) = own.server.as_ref().map(LocalServer::status) else {
            return;
        };
        own.status = status;
        let Status::Ready { address, token } = &own.status else {
            return;
        };
        let session = Some((address.clone(), token.clone()));
        if own.session == session {
            return;
        }
        match live::use_session(cx, address, token) {
            Ok(()) => own.session = session,
            Err(error) => own.status = Status::Failed(error.to_string()),
        }
    });
}

/// A session ends some day, and the app's own server gives it another.
fn renew(cx: &mut App) {
    let refused = matches!(
        Live::get(cx).and_then(Live::connection),
        Some(ConnectionStatus::AuthenticationNeeded { .. })
    );
    if refused {
        cx.update_global::<OwnServer, _>(|own, _| {
            if let Some(server) = &mut own.server {
                server.renew();
            }
        });
    }
}

/// `None` without a server of its own, or once it is ready.
pub fn waiting(cx: &App) -> Option<Waiting> {
    match &cx.try_global::<OwnServer>()?.status {
        Status::Starting => Some(Waiting::Starting(STARTING.into())),
        Status::Progress(message) => Some(Waiting::Starting(message.clone().into())),
        Status::Failed(reason) => Some(Waiting::Failed(reason.clone().into())),
        Status::Ready { .. } => None,
    }
}

/// Starts the server once more.
pub fn retry(cx: &mut App) {
    cx.update_global::<OwnServer, _>(|own, _| {
        let old = own.server.take();
        // Stopping the old keeper can take seconds; the new one waits for the data folder.
        std::thread::spawn(move || drop(old));
        (own.server, own.status) = launch(&own.plan, &own.changed);
        own.session = None;
    });
}
