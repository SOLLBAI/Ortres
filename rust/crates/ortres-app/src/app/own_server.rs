//! The app's own server as the window knows it: starting, ready or failed.

use std::sync::Arc;

use gpui_kit::*;
use ortres_client::connection::ConnectionStatus;
use tokio::sync::Notify;

use super::local_server::{Exposure, LocalServer, Plan, Status};
use super::update_offer;
use crate::live::{self, Live, PreferencesError};

pub const STARTING: &str = "Connecting…";
pub const FAILED: &str = "Ortres could not start";
pub const RETRY: &str = "Retry";
pub const OFF_TITLE: &str = "This computer is off";
pub const OFF_NOTE: &str = "Turn it back on, or connect a different computer.";
pub const OFF_ACTION: &str = "Open Environments";

/// Whether this computer runs a server (`localEnvironmentEnabled`), read once at start.
pub const PREFERENCE: &str = "localEnvironmentEnabled";

/// What this start did about a server of its own. Missing for a copy that brings none.
struct LocalEnvironment {
    is_on: bool,
}

impl Global for LocalEnvironment {}

/// Whether the app runs its own server; `None` for a copy that brings none.
pub fn local_environment(cx: &App) -> Option<bool> {
    cx.try_global::<LocalEnvironment>().map(|it| it.is_on)
}

/// What the next start reads; the user who never chose has the server on.
fn is_chosen(cx: &App) -> bool {
    let live = Live::get(cx);
    let chosen = live.and_then(|live| live.preferences().values().get(PREFERENCE));
    chosen.and_then(serde_json::Value::as_bool) != Some(false)
}

/// Keeps the choice and starts the app again, as the desktop app does.
pub fn set_local_environment(is_on: bool, cx: &mut App) -> Result<(), PreferencesError> {
    live::save_preferences(cx, &[(PREFERENCE, is_on.into())])?;
    update_offer::restart(cx);
    Ok(())
}

/// Nothing to show: this computer is off and no other one is saved or connected.
pub fn is_off_and_alone(cx: &App) -> bool {
    local_environment(cx) == Some(false)
        && Live::get(cx)
            .is_none_or(|live| live.saved().is_empty() && live.environments().is_empty())
}

/// Why the app's server does not run as the user asked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    /// What was being changed; `None` for the choice read at start.
    pub change: Option<Change>,
    pub reason: SharedString,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Network,
    ServeOn,
    ServeOff,
}

pub struct OwnServer {
    plan: Plan,
    /// What the running server was asked for.
    exposure: Exposure,
    /// What to go back to until a server runs with `exposure`.
    pending: Option<(Option<Change>, Exposure)>,
    refusal: Option<Refusal>,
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

fn launch(
    plan: &Plan,
    exposure: Exposure,
    fallback: Option<Exposure>,
    changed: &Arc<Notify>,
) -> (Option<LocalServer>, Status) {
    let notify = Arc::clone(changed);
    match LocalServer::start(plan, exposure, fallback, move || notify.notify_one()) {
        Ok(server) => (Some(server), Status::Starting),
        Err(error) => (None, Status::Failed(error.to_string())),
    }
}

/// Starts the server of `plan` and connects [`Live`] to it once it is ready.
pub fn start(plan: Plan, cx: &mut App) {
    let is_on = is_chosen(cx);
    cx.set_global(LocalEnvironment { is_on });
    if !is_on {
        return;
    }
    let changed = Arc::new(Notify::new());
    // Read before the server starts; without the choice it serves this computer only.
    let exposure = Live::get(cx).map_or_else(Exposure::default, |live| {
        Exposure::saved(live.preferences().values())
    });
    let local = Exposure::default();
    let fallback = (exposure != local).then_some(local);
    let (server, status) = launch(&plan, exposure, fallback, &changed);
    cx.set_global(OwnServer {
        plan,
        exposure,
        pending: fallback.map(|previous| (None, previous)),
        refusal: None,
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
        let Some(server) = &own.server else {
            return;
        };
        let (status, fell_back) = (server.status(), server.take_fallback());
        own.status = status;
        if let Some(reason) = fell_back
            && let Some((change, previous)) = own.pending.take()
        {
            own.exposure = previous;
            own.refusal = Some(Refusal {
                change,
                reason: reason.into(),
            });
            // A choice read at start stays saved: what refuses it may go away.
            if change.is_some() {
                save(previous, cx);
            }
        }
        let Status::Ready { address, token } = &own.status else {
            return;
        };
        let session = Some((address.clone(), token.clone()));
        own.pending = None;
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

fn save(exposure: Exposure, cx: &mut App) {
    if let Err(error) = live::save_preferences(cx, &exposure.preferences()) {
        eprintln!("{error}");
    }
}

/// What the app's own server was started with; `None` without a server of its own.
pub fn exposure(cx: &App) -> Option<Exposure> {
    Some(cx.try_global::<OwnServer>()?.exposure)
}

pub fn refusal(cx: &App) -> Option<Refusal> {
    cx.try_global::<OwnServer>()?.refusal.clone()
}

pub fn clear_refusal(cx: &mut App) {
    if cx.has_global::<OwnServer>() {
        cx.update_global::<OwnServer, _>(|own, _| own.refusal = None);
    }
}

/// Keeps the choice and starts the server again with it, which interrupts what runs. A server
/// that does not start with it goes back to what it had, unless that lets more in.
pub fn set_exposure(
    exposure: Exposure,
    change: Change,
    cx: &mut App,
) -> Result<(), PreferencesError> {
    live::save_preferences(cx, &exposure.preferences())?;
    if !cx.has_global::<OwnServer>() {
        return Ok(());
    }
    cx.update_global::<OwnServer, _>(|own, _| {
        let fallback = exposure.fallback(own.exposure);
        own.exposure = exposure;
        own.pending = fallback.map(|previous| (Some(change), previous));
        own.refusal = None;
        relaunch(own, fallback);
    });
    cx.refresh_windows();
    Ok(())
}

fn relaunch(own: &mut OwnServer, fallback: Option<Exposure>) {
    let old = own.server.take();
    // Stopping the old keeper can take seconds; the new one waits for the data folder.
    std::thread::spawn(move || drop(old));
    (own.server, own.status) = launch(&own.plan, own.exposure, fallback, &own.changed);
    own.session = None;
}

/// Starts the server once more.
pub fn retry(cx: &mut App) {
    cx.update_global::<OwnServer, _>(|own, _| {
        let fallback = own.pending.map(|(_, previous)| previous);
        relaunch(own, fallback);
    });
}

#[cfg(test)]
mod tests {
    use core::prelude::v1::test;

    use gpui_kit::TestAppContext;

    use super::*;

    #[gpui_kit::test]
    fn first_run_recovery_waits_for_the_local_server(cx: &mut TestAppContext) {
        use std::time::Duration;

        use super::super::local_server::{Home, Programs};
        use crate::screens::welcome;
        use crate::theme::Theme;

        let folder = std::env::temp_dir().join(ortres_client::thread_commands::uuid_v4().unwrap());
        let keeper = folder.join("ortres-app");
        let programs_folder = folder.join("ortresd");
        let server = programs_folder.join(format!("ortresd{}", std::env::consts::EXE_SUFFIX));
        std::fs::create_dir_all(&programs_folder).unwrap();
        std::fs::write(&server, []).unwrap();
        let programs = Programs::beside(&keeper).unwrap();
        std::fs::remove_file(server).unwrap();
        std::fs::remove_dir(programs_folder).unwrap();
        std::fs::remove_dir(&folder).unwrap();

        cx.update(|cx| {
            cx.set_global(Live::offline());
            welcome::watch(cx);
            cx.set_global(OwnServer {
                plan: Plan {
                    keeper,
                    programs,
                    home: Home::new(None, &folder).unwrap(),
                },
                exposure: Exposure::default(),
                pending: None,
                refusal: None,
                server: None,
                status: Status::Starting,
                session: None,
                changed: Arc::default(),
            });
        });
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_secs(5));
        cx.run_until_parked();
        cx.update(|cx| {
            assert!(matches!(waiting(cx), Some(Waiting::Starting(_))));
            assert!(welcome::recovery(&Theme::dark(), cx).is_none());
            cx.update_global::<OwnServer, _>(|own, _| {
                own.status = Status::Ready {
                    address: "http://127.0.0.1:1".into(),
                    token: "test".into(),
                };
            });
            assert!(waiting(cx).is_none());
            assert!(welcome::recovery(&Theme::dark(), cx).is_none());
        });
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_secs(5));
        cx.run_until_parked();
        cx.update(|cx| assert!(welcome::recovery(&Theme::dark(), cx).is_some()));
    }

    #[gpui_kit::test]
    fn the_server_goes_off_and_comes_back(cx: &mut TestAppContext) {
        cx.update(|cx| {
            cx.set_global(Live::offline());
            assert_eq!(local_environment(cx), None);
            assert!(!is_off_and_alone(cx));
            assert!(is_chosen(cx));
            live::save_preferences(cx, &[(PREFERENCE, false.into())]).unwrap();
            assert!(!is_chosen(cx));
            cx.set_global(LocalEnvironment { is_on: false });
            assert!(is_off_and_alone(cx));
            live::save_preferences(cx, &[(PREFERENCE, true.into())]).unwrap();
            assert!(is_chosen(cx));
        });
    }
}
