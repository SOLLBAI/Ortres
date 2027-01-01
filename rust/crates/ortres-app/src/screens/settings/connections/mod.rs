//! Settings → Environments (S2, #4166): `EnvironmentsMap.tsx` and, as a list, `ConnectionsSettings.tsx`,
//! `SavedEnvironmentRows.tsx`, `LinkedEnvironmentsSettings.tsx` and `LoadBalancingSettings.tsx`.
//! Ortres Connect is left out because the web app of this fork has no sign-in for it.

mod add;
pub(crate) mod diagnosis;
mod link;
mod linking;
mod map;
mod routes;
mod rules;
mod several;
pub mod strings;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui_kit::assets::IconName;
use gpui_kit::component::button::{Button as KitButton, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::{Icon, Sizable as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use ortres_client::connection::ConnectionStatus;
use ortres_client::supervisor::reducer::{
    ConnectionAttemptError, ConnectionAttemptStage, ConnectionTransientReason, NetworkStatus,
    SupervisorConnectionPhase, SupervisorConnectionState,
};
use serde_json::{Value, json};

use super::connected::Notice;
use crate::app::own_server;
use crate::data::{
    ACCESS_WRITE, DataError, LOCAL_ENVIRONMENT, PermissionStatus, RoutingPermission, SETTINGS_WRITE,
};
use crate::live::{self, Live};
use crate::theme::Theme;
use crate::ui::settings_target;
use crate::ui::{
    AlertDialog, Button, ButtonSize, ButtonVariant, Choice, Dialog, IconButton, SegmentedTab,
    SegmentedTabs, SettingsPageContainer, SettingsRow, SettingsSection, Switch, SwitchSize,
};

pub use add::{Added, PairingForm};
use diagnosis::{
    Diagnosis, Hop, diagnose, is_unsupported, retrying, route_label, security, waits_for_approval,
};
use link::{LinkDialog, Linked};
use linking::{Back, Machine};
use map::graph::{self, Outgoing, Phase};
use map::{FleetMap, listed};
use routes::routes_label;
use rules::{
    Health, KINDS, Link, LinkState, Scopes, detected_kind, link_urls, load_preference,
    machine_kind, mcp_url, offers_links, session_scopes, status,
};
pub use rules::{PairingFields, address, can_pair, pairing_fields, read_pairing_link};
use several::{Finished, SeveralDialog};
use strings as copy;

const ACCESS_READ: &str = "access:read";
const SESSION_TIMEOUT: Duration = Duration::from_secs(10);

/// One environment as the page sees it.
#[derive(Clone)]
struct Place {
    /// The name this app has for its connection.
    key: String,
    environment_id: String,
    label: String,
    address: Option<String>,
    /// Every address it was paired with, the preferred one first.
    routes: Vec<String>,
    /// The address in use, or being tried.
    active: Option<String>,
    /// Addresses whose token the host refused.
    refused: Vec<String>,
    /// Paired by this app, so it can be switched off and removed.
    is_saved: bool,
    /// `None` is switched off.
    status: Option<ConnectionStatus>,
    state: Option<SupervisorConnectionState>,
    config: Option<Arc<Value>>,
    permission: PermissionStatus,
}

impl Place {
    fn is_connected(&self) -> bool {
        self.status == Some(ConnectionStatus::Connected)
    }

    /// Unknown scopes leave the decision to the server.
    fn holds(&self, scope: &str) -> bool {
        match &self.permission {
            PermissionStatus::Unknown => true,
            PermissionStatus::Granted(scopes) => scopes.iter().any(|held| held == scope),
        }
    }

    fn diagnosis(&self) -> Option<Diagnosis> {
        let config = self.config.as_deref().unwrap_or(&Value::Null);
        let version = config["environment"]["serverVersion"].as_str();
        diagnose(&self.label, self.state.as_ref()?, version)
    }

    fn shows_links(&self) -> bool {
        self.is_connected()
            && self.holds(ACCESS_READ)
            && self.config.as_deref().is_some_and(offers_links)
    }
}

/// The server of the command line, then the saved environments in the order they were added.
fn places(cx: &App) -> Vec<Place> {
    let Some(live) = Live::get(cx) else {
        return Vec::new();
    };
    let read = |key: &str, label: &str, routes: Vec<String>, is_saved: bool| {
        let environment = live
            .data()
            .and_then(|data| data.environment(Some(key)).ok());
        let config = environment.as_ref().and_then(|it| it.server_config());
        let text = |name: &str| config.as_ref()?["environment"][name].as_str();
        Place {
            key: key.to_owned(),
            environment_id: text("environmentId").unwrap_or(key).to_owned(),
            label: text("label").unwrap_or(label).to_owned(),
            address: routes.first().cloned(),
            routes,
            active: environment.as_ref().and_then(|it| it.address()),
            refused: environment
                .as_ref()
                .and_then(|it| it.connection_state())
                .map(|state| state.refused_route_ids)
                .unwrap_or_default(),
            is_saved,
            status: environment.as_ref().map(|it| it.status()),
            state: environment.as_ref().and_then(|it| it.connection_state()),
            permission: environment.map_or(PermissionStatus::Unknown, |it| it.permission_status()),
            config: config.clone(),
        }
    };
    let own = live
        .data()
        .filter(|data| data.environment(Some(LOCAL_ENVIRONMENT)).is_ok())
        .map(|_| {
            let address = live.web_base_url().map(|it| it.to_string());
            let routes = address.into_iter().collect();
            read(LOCAL_ENVIRONMENT, copy::THIS_MACHINE, routes, false)
        });
    let saved = live.saved().iter().map(|it| {
        let routes = it.addresses().map(str::to_owned).collect();
        let mut place = read(&it.id, &it.label, routes, true);
        if let Some(ssh) = &it.ssh {
            over_ssh(
                &mut place,
                &ssh.display(),
                it.enabled,
                live.ssh_problem(&it.id),
            );
        }
        place
    });
    own.into_iter().chain(saved).collect()
}

/// A computer reached over SSH shows its host: the address is the end of a tunnel here, which no
/// one else can use. There is no connection before the tunnel is there.
fn over_ssh(place: &mut Place, host: &str, is_enabled: bool, problem: &str) {
    let route = format!("ssh://{host}");
    place.address = None;
    place.active = place.active.take().map(|_| route.clone());
    place.routes = vec![route];
    if is_enabled && place.status.is_none() {
        place.status = Some(if problem.is_empty() {
            ConnectionStatus::Connecting {
                stage: ConnectionAttemptStage::Opening,
                last_failure: None,
            }
        } else {
            ConnectionStatus::Offline {
                reason: problem.to_owned(),
                retry_at_ms: None,
            }
        });
    }
}

/// `EnvironmentConnectionPhase`
fn phase(place: &Place) -> Phase {
    let Some(state) = &place.state else {
        return match &place.status {
            Some(ConnectionStatus::Connected) => Phase::Connected,
            Some(ConnectionStatus::Connecting {
                last_failure: None, ..
            }) => Phase::Connecting,
            Some(ConnectionStatus::Connecting { .. } | ConnectionStatus::Offline { .. }) => {
                Phase::Reconnecting
            }
            Some(ConnectionStatus::AuthenticationNeeded { .. }) => Phase::Failed,
            Some(ConnectionStatus::Disconnected) | None => Phase::Available,
        };
    };
    match state.phase {
        SupervisorConnectionPhase::Available => Phase::Available,
        SupervisorConnectionPhase::Offline => Phase::Offline,
        SupervisorConnectionPhase::Connecting
            if state.attempt <= 1 && state.last_failure.is_none() =>
        {
            Phase::Connecting
        }
        SupervisorConnectionPhase::Connecting | SupervisorConnectionPhase::Backoff => {
            Phase::Reconnecting
        }
        SupervisorConnectionPhase::Connected => Phase::Connected,
        SupervisorConnectionPhase::Blocked if is_unsupported(state) => Phase::Unsupported,
        SupervisorConnectionPhase::Blocked => Phase::Failed,
    }
}

fn machine_of(place: &Place) -> Machine {
    let config = place.config.as_deref();
    let gives_codes = config.is_some_and(|config| {
        config["environment"]["capabilities"]["peerLinkPairingCodes"] == true
    });
    Machine {
        key: place.key.clone(),
        environment_id: place.environment_id.clone(),
        label: place.label.clone(),
        kind: machine_kind(config),
        urls: link_urls(config, place.address.as_deref()),
        is_linked: false,
        can_mint: place.is_connected() && place.holds(ACCESS_WRITE) && gives_codes,
        blocked: None,
        through: None,
        back: Back::Hidden,
    }
}

/// `linkBackOffer`: whether linking to `target` can also link it back. `links` are its own.
fn link_back(source: &Place, from: &Machine, target: &Place, links: Option<&[Link]>) -> Back {
    if !source.is_connected() || !target.is_connected() {
        return Back::Hidden;
    }
    let (here, there) = (&source.label, &target.label);
    if !target.config.as_deref().is_some_and(offers_links) {
        return Back::Blocked(copy::back_links_off(there));
    }
    if !target.holds(ACCESS_WRITE) {
        return Back::Blocked(copy::back_no_links(there));
    }
    if !from.can_mint {
        return Back::Blocked(copy::back_no_codes(here, there));
    }
    if from.urls.is_empty() {
        return Back::Blocked(copy::back_no_address(here, there));
    }
    // Unknown or already there: offering it could replace a working token.
    let is_free = links.is_some_and(|links| {
        !links
            .iter()
            .any(|it| it.environment_id == source.environment_id && !it.is_expired())
    });
    if is_free { Back::Offered } else { Back::Hidden }
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as i64)
}

fn machine_icon(kind: &str) -> IconName {
    match kind {
        "cloud" => IconName::Cloud,
        "linux" => IconName::Terminal,
        "desktop" => IconName::Monitor,
        "laptop" => IconName::Laptop,
        "mac-mini" => IconName::HardDrive,
        "mac-studio" => IconName::PcCase,
        _ => IconName::Server,
    }
}

enum Permissions {
    Checking,
    Granted(Vec<String>),
    Rejected,
    Failed,
}

enum Links {
    Loading,
    Loaded(Vec<Link>),
    Failed(String),
}

/// Below this width there is no room for the map.
const MAP_WIDTH: f32 = 768.;

/// What a person is asked before it happens.
#[derive(Clone)]
enum Question {
    /// Turning the server of this computer off or on restarts the app.
    LocalEnvironment {
        turns_on: bool,
    },
    Remove {
        key: String,
        label: String,
    },
    RemoveRoute {
        key: String,
        label: String,
        address: String,
    },
    Forget {
        key: String,
        environment_id: String,
        label: String,
    },
}

pub struct ConnectionsScreen {
    recorded: Option<Vec<Place>>,
    now: i64,
    notice: Option<Notice>,
    routes_open: HashSet<String>,
    permissions_open: HashSet<String>,
    diagnosis_open: HashSet<String>,
    countdown: Option<Task<()>>,
    permissions: HashMap<String, Permissions>,
    links: HashMap<String, Links>,
    /// Links being forgotten: the connection and the other machine.
    forgetting: HashSet<(String, String)>,
    question: Option<Question>,
    balance_open: bool,
    sharing_open: bool,
    adding: Option<(Entity<PairingForm>, Subscription)>,
    linking: Option<(Entity<LinkDialog>, [Subscription; 2])>,
    several: Option<(Entity<SeveralDialog>, [Subscription; 2])>,
    /// `None` until a person chooses: the map, where there is room for it.
    shows_map: Option<bool>,
    is_map: bool,
    fleet: Option<(Entity<FleetMap>, [Subscription; 2])>,
    _live: Subscription,
}

impl ConnectionsScreen {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let mut this = Self {
            recorded: None,
            now: now(),
            notice: None,
            routes_open: HashSet::new(),
            permissions_open: HashSet::new(),
            diagnosis_open: HashSet::new(),
            countdown: None,
            permissions: HashMap::new(),
            links: HashMap::new(),
            forgetting: HashSet::new(),
            question: None,
            balance_open: false,
            sharing_open: false,
            adding: None,
            linking: None,
            several: None,
            shows_map: None,
            is_map: false,
            fleet: None,
            _live: cx.observe_global::<Live>(|this, cx| {
                this.sync(cx);
                cx.notify();
            }),
        };
        this.sync(cx);
        this
    }

    fn places(&self, cx: &App) -> Vec<Place> {
        self.recorded.clone().unwrap_or_else(|| places(cx))
    }

    /// Asks each connected environment once for what the page shows of it, and forgets the
    /// answers of the others.
    fn sync(&mut self, cx: &mut Context<Self>) {
        if self.recorded.is_some() {
            return;
        }
        self.now = now();
        let places = places(cx);
        self.count_down(&places, cx);
        let connected = |key: &String| {
            let place = places.iter().find(|it| it.key == *key);
            place.is_some_and(Place::is_connected)
        };
        self.permissions.retain(|key, _| connected(key));
        self.links.retain(|key, _| connected(key));
        for place in &places {
            if place.shows_links() && !self.links.contains_key(&place.key) {
                self.load_links(place.key.clone(), cx);
            }
            if place.is_connected()
                && self.permissions_open.contains(&place.key)
                && !self.permissions.contains_key(&place.key)
            {
                self.load_permissions(place.key.clone(), cx);
            }
        }
    }

    /// Draws the seconds to the next attempt while one is waited for.
    fn count_down(&mut self, places: &[Place], cx: &mut Context<Self>) {
        let retries = places.iter().filter_map(|it| it.state.as_ref()?.retry_at);
        let last = retries.max().and_then(|at| i64::try_from(at).ok());
        self.countdown = last.filter(|at| *at > self.now).map(|at| {
            cx.spawn(async move |this, cx| {
                while now() < at {
                    cx.background_executor().timer(Duration::from_secs(1)).await;
                    let drawn = this.update(cx, |this, cx| {
                        this.now = now();
                        cx.notify();
                    });
                    if drawn.is_err() {
                        break;
                    }
                }
            })
        });
    }

    fn retry(&mut self, key: &str, cx: &mut Context<Self>) {
        live::ssh::retry(cx, key);
    }

    fn toggle_diagnosis(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.diagnosis_open.remove(key) {
            self.diagnosis_open.insert(key.to_owned());
        }
        cx.notify();
    }

    fn load_links(&mut self, key: String, cx: &mut Context<Self>) {
        self.links.entry(key.clone()).or_insert(Links::Loading);
        let environment = key.clone();
        live::run(
            cx,
            move |data| async move {
                data.call(Some(&environment), "peerLinks.list", json!({}))
                    .await
            },
            move |this: &mut Self, result, cx| {
                let links = match result {
                    Ok(answer) => match serde_json::from_value(answer["links"].clone()) {
                        Ok(links) => Links::Loaded(links),
                        Err(error) => Links::Failed(error.to_string()),
                    },
                    Err(error) => Links::Failed(error.to_string()),
                };
                this.now = now();
                this.links.insert(key, links);
                cx.notify();
            },
        );
    }

    fn load_permissions(&mut self, key: String, cx: &mut Context<Self>) {
        self.permissions.insert(key.clone(), Permissions::Checking);
        let environment = key.clone();
        live::run(
            cx,
            move |data| async move {
                let session = data
                    .environment(Some(&environment))?
                    .session()
                    .ok_or(DataError::NotConnected)?;
                Ok(session
                    .http()
                    .get(&["api", "auth", "session"], &[], SESSION_TIMEOUT)
                    .await)
            },
            move |this: &mut Self, result, cx| {
                let permissions = match result {
                    Ok(Ok(session)) => match session_scopes(&session) {
                        Scopes::Granted(scopes) => Permissions::Granted(scopes),
                        Scopes::Rejected => Permissions::Rejected,
                    },
                    _ => Permissions::Failed,
                };
                this.permissions.insert(key, permissions);
                cx.notify();
            },
        );
    }

    /// The details of the map open with the routes shown, so there the set holds the closed ones.
    fn shows_routes(&self, key: &str) -> bool {
        self.routes_open.contains(key) != self.is_map
    }

    fn toggle_routes(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.routes_open.remove(key) {
            self.routes_open.insert(key.to_owned());
        }
        cx.notify();
    }

    fn toggle_permissions(&mut self, key: &str, cx: &mut Context<Self>) {
        // An answer that failed is asked for again when the list is opened again.
        if self.permissions_open.remove(key) {
            self.permissions.remove(key);
        } else {
            self.permissions_open.insert(key.to_owned());
            self.sync(cx);
        }
        cx.notify();
    }

    fn set_enabled(&mut self, key: &str, enabled: bool, cx: &mut Context<Self>) {
        if let Err(error) = live::set_environment_enabled(cx, key, enabled) {
            let title = if enabled {
                copy::ON_FAILED
            } else {
                copy::OFF_FAILED
            };
            self.notice = Some(Notice::error(title, error));
        }
        cx.notify();
    }

    fn set_icon(&mut self, key: String, kind: Option<&'static str>, cx: &mut Context<Self>) {
        let payload = json!({ "patch": { "environmentIcon": kind } });
        live::run(
            cx,
            move |data| async move {
                data.call(Some(&key), "server.updateSettings", payload)
                    .await
            },
            |this: &mut Self, result, cx| {
                if let Err(error) = result {
                    this.notice = Some(Notice::error(copy::ICON_FAILED, error));
                    cx.notify();
                }
            },
        );
    }

    fn copy_mcp_url(&mut self, url: String, cx: &mut Context<Self>) {
        self.notice = Some(Notice::success(
            copy::MCP_URL_COPIED,
            copy::mcp_url_note(&url),
        ));
        cx.write_to_clipboard(ClipboardItem::new_string(url));
        cx.notify();
    }

    fn answer(&mut self, cx: &mut Context<Self>) {
        cx.notify();
        match self.question.take() {
            None => {}
            Some(Question::LocalEnvironment { turns_on }) => {
                if let Err(error) = own_server::set_local_environment(turns_on, cx) {
                    self.notice = Some(Notice::error(copy::LOCAL_FAILED, error));
                }
            }
            Some(Question::RemoveRoute { key, address, .. }) => {
                if let Err(error) = live::remove_route(cx, &key, &address) {
                    self.notice = Some(Notice::error(copy::REMOVE_FAILED, error));
                }
            }
            Some(Question::Remove { key, .. }) => {
                if let Err(error) = live::remove_environment(cx, &key) {
                    self.notice = Some(Notice::error(copy::REMOVE_FAILED, error));
                }
            }
            Some(Question::Forget {
                key,
                environment_id,
                label,
            }) => self.forget(key, environment_id, label, cx),
        }
    }

    fn forget(
        &mut self,
        key: String,
        environment_id: String,
        label: String,
        cx: &mut Context<Self>,
    ) {
        let busy = (key.clone(), environment_id.clone());
        self.forgetting.insert(busy.clone());
        let environment = key.clone();
        live::run(
            cx,
            move |data| async move {
                let payload = json!({ "environmentId": environment_id });
                data.call(Some(&environment), "peerLinks.unlink", payload)
                    .await
            },
            move |this: &mut Self, result, cx| {
                this.forgetting.remove(&busy);
                match result {
                    Ok(answer) => {
                        if answer["removed"] == true && answer["endedThere"] == false {
                            this.notice = Some(Notice {
                                variant: crate::ui::AlertVariant::Warning,
                                title: copy::did_not_answer(&label).into(),
                                detail: copy::revoke_there(&label).into(),
                            });
                        }
                        this.load_links(key, cx);
                    }
                    Err(error) => {
                        this.notice = Some(Notice::error(copy::FORGET_FAILED, error));
                    }
                }
                cx.notify();
            },
        );
    }

    /// `route_for` is the key of the environment the address is a further route to.
    fn show_add(
        &mut self,
        host: Option<String>,
        route_for: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let name = route_for.as_ref().and_then(|key| {
            let place = self.places(cx).into_iter().find(|it| it.key == *key)?;
            Some(place.label)
        });
        let form = cx.new(|cx| {
            let mut form = PairingForm::new(window, cx);
            if let Some(key) = route_for {
                form = form.for_route(key);
            }
            match host {
                Some(host) => form.with_host(&host, window, cx),
                None => form,
            }
        });
        let added = cx.subscribe(&form, move |this, _, _: &Added, cx| {
            this.adding = None;
            this.notice = Some(match &name {
                Some(name) => Notice::success(copy::ROUTE_ADDED, copy::route_added_note(name)),
                None => Notice::success(copy::ADDED, copy::ADDED_NOTE),
            });
            cx.notify();
        });
        self.adding = Some((form, added));
        cx.notify();
    }

    /// `source` as a machine, and the others of this app that it can be linked to.
    fn machines(&self, source: &Place, cx: &App) -> (Machine, Vec<Machine>) {
        let places = self.places(cx);
        let links = |key: &str| match self.links.get(key) {
            Some(Links::Loaded(links)) => Some(links.as_slice()),
            _ => None,
        };
        let linked = links(&source.key);
        let from = machine_of(source);
        let of = |place: &Place| {
            let mut machine = machine_of(place);
            machine.is_linked = linked
                .unwrap_or_default()
                .iter()
                .any(|it| it.environment_id == place.environment_id && !it.is_expired());
            machine.blocked = if linked.is_none() {
                Some(copy::NOT_KNOWN)
            } else if machine.is_linked {
                Some(copy::ALREADY)
            } else if !place.is_connected() {
                Some(copy::NOT_REACHED)
            } else if !machine.can_mint {
                Some(copy::NO_CODES)
            } else {
                machine.urls.is_empty().then_some(copy::NO_ADDRESS)
            };
            machine.back = link_back(source, &from, place, links(&place.key));
            machine
        };
        let mut machines: Vec<Machine> = places
            .iter()
            .filter(|it| it.key != source.key && it.environment_id != source.environment_id)
            .map(of)
            .collect();
        // Machines at the end of another environment's link at full access.
        for via in &places {
            if via.key == source.key || !via.shows_links() || !via.holds(ACCESS_WRITE) {
                continue;
            }
            for link in links(&via.key).unwrap_or_default() {
                let is_usable = matches!(link.state(self.now), LinkState::Reachable(_));
                if link.access != "full-access"
                    || !is_usable
                    || link.environment_id == source.environment_id
                {
                    continue;
                }
                let through = Some((via.key.clone(), via.label.clone()));
                let known = machines
                    .iter_mut()
                    .find(|it| it.environment_id == link.environment_id);
                match known {
                    Some(known) if known.through.is_none() => known.through = through,
                    Some(_) => {}
                    None => machines.push(Machine {
                        key: link.environment_id.clone(),
                        environment_id: link.environment_id.clone(),
                        label: link.label.clone(),
                        kind: "server".to_owned(),
                        urls: link.urls.clone(),
                        is_linked: linked
                            .unwrap_or_default()
                            .iter()
                            .any(|it| it.environment_id == link.environment_id && !it.is_expired()),
                        can_mint: false,
                        blocked: Some(copy::NOT_REACHED),
                        through,
                        back: Back::Hidden,
                    }),
                }
            }
        }
        (from, machines)
    }

    /// `target` is a machine by its environment, with the address its links name.
    fn show_link(
        &mut self,
        source: &Place,
        target: Option<(String, Option<String>)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (from, machines) = self.machines(source, cx);
        let (key, label) = (source.key.clone(), source.label.clone());
        let picked = target
            .as_ref()
            .and_then(|(id, _)| listed(&machines, id))
            .map(|it| it.key.clone());
        let dialog = cx.new(|cx| {
            let dialog = LinkDialog::new(from, machines, window, cx);
            match (picked, target) {
                (Some(key), _) => dialog.pick(&key),
                (None, Some((_, Some(address)))) => dialog.at(&address, window, cx),
                _ => dialog,
            }
        });
        let events = [
            cx.subscribe(&dialog, |this, _, _: &DismissEvent, cx| {
                this.linking = None;
                cx.notify();
            }),
            cx.subscribe(&dialog, move |this, _, linked: &Linked, cx| {
                this.linking = None;
                this.notice = Some(match &linked.back {
                    None => Notice::success(copy::linked(&linked.label), ""),
                    Some(Ok(())) => Notice::success(copy::linked_both(&label, &linked.label), ""),
                    Some(Err(error)) => {
                        Notice::error(copy::back_failed(&label, &linked.label), error)
                    }
                });
                this.load_links(key.clone(), cx);
                if linked.back.is_some()
                    && let Some(target) = &linked.target
                {
                    this.load_links(target.clone(), cx);
                }
                cx.notify();
            }),
        ];
        self.linking = Some((dialog, events));
        cx.notify();
    }

    fn show_several(
        &mut self,
        source: &Place,
        picked: &[String],
        only: bool,
        cx: &mut Context<Self>,
    ) {
        let (from, mut machines) = self.machines(source, cx);
        // Those only another machine is linked to need a code each.
        let places = self.places(cx);
        machines.retain(|it| places.iter().any(|place| place.key == it.key));
        let key = source.key.clone();
        let dialog = cx.new(|_| SeveralDialog::new(from, machines).picked(picked, only));
        let events = [
            cx.subscribe(&dialog, |this, _, _: &DismissEvent, cx| {
                this.several = None;
                cx.notify();
            }),
            cx.subscribe(&dialog, move |this, _, Finished(targets), cx| {
                this.load_links(key.clone(), cx);
                for target in targets {
                    this.load_links(target.clone(), cx);
                }
            }),
        ];
        self.several = Some((dialog, events));
        cx.notify();
    }

    fn show_map(&mut self, places: &[Place], window: &mut Window, cx: &mut Context<Self>) {
        if self.fleet.is_none() {
            let map = cx.new(|cx| FleetMap::new(window, cx));
            let events = [
                cx.observe(&map, |_, _, cx| cx.notify()),
                cx.subscribe_in(&map, window, |this, map, wish, window, cx| {
                    this.grant(map, wish, window, cx);
                }),
            ];
            self.fleet = Some((map, events));
        }
        let known = places.iter().map(|place| {
            let environment = self.on_map(place);
            (
                place.environment_id.clone(),
                place.label.clone(),
                environment,
            )
        });
        let graph = graph::build(known.collect(), self.now);
        if let Some((map, _)) = &self.fleet {
            map.update(cx, |map, _| map.show(graph));
        }
    }

    fn on_map(&self, place: &Place) -> graph::Environment {
        let config = place.config.as_deref();
        let offers = config.is_some_and(offers_links);
        let outgoing = if !place.is_connected() {
            Outgoing::Unknown
        } else if !offers {
            Outgoing::Off
        } else if !place.holds(ACCESS_READ) {
            Outgoing::Unknown
        } else {
            match self.links.get(&place.key) {
                None | Some(Links::Loading) => Outgoing::Loading,
                Some(Links::Loaded(links)) => Outgoing::Loaded(links.clone()),
                Some(Links::Failed(error)) => Outgoing::Failed(error.clone()),
            }
        };
        graph::Environment {
            key: place.key.clone(),
            machine: machine_kind(config),
            phase: phase(place),
            enabled: place.status.is_some(),
            waits_for_approval: place.state.as_ref().is_some_and(waits_for_approval),
            route: place.routes.first().map_or("", |it| route_label(it)),
            outgoing,
            offers_links: offers,
            can_write: place.holds(ACCESS_WRITE),
            has_address: !link_urls(config, place.address.as_deref()).is_empty(),
        }
    }

    fn save_preference(&mut self, key: &'static str, value: Value, cx: &mut Context<Self>) {
        if let Err(error) = live::save_preferences(cx, &[(key, value)]) {
            self.notice = Some(Notice::error(copy::BALANCE_FAILED, error));
        }
        cx.notify();
    }

    /// "This app": whether agents run on this computer.
    fn this_app(&self, is_on: bool, cx: &mut Context<Self>) -> SettingsSection {
        let this = cx.weak_entity();
        let note = if is_on {
            copy::LOCAL_ON_NOTE
        } else {
            copy::LOCAL_OFF_NOTE
        };
        SettingsSection::new("this-app", copy::THIS_APP).child(
            SettingsRow::new("local-environment", copy::LOCAL_ENVIRONMENT)
                .description(note)
                .control(
                    Switch::new("local-environment-switch")
                        .size(SwitchSize::Sm)
                        .checked(is_on)
                        .aria_label(copy::LOCAL_ENVIRONMENT)
                        .on_change(move |turns_on, _, cx| {
                            let turns_on = *turns_on;
                            let _ = this.update(cx, |this, cx| {
                                this.question = Some(Question::LocalEnvironment { turns_on });
                                cx.notify();
                            });
                        }),
                ),
        )
    }

    fn environments(
        &self,
        places: &[Place],
        has_room: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> SettingsSection {
        let mut section = SettingsSection::new("environments", copy::ENVIRONMENTS).header_action(
            Button::new("environments-add")
                .icon(IconName::Plus)
                .label(copy::ADD)
                .variant(ButtonVariant::Outline)
                .size(ButtonSize::Xs)
                .on_click(cx.listener(|this, _: &ClickEvent, window, cx| {
                    this.show_add(None, None, window, cx);
                })),
        );
        if has_room {
            let this = cx.weak_entity();
            let tabs = vec![
                SegmentedTab::new("map", copy::MAP),
                SegmentedTab::new("list", copy::LIST),
            ];
            let chosen = if self.is_map { "map" } else { "list" };
            section = section.title_action(
                SegmentedTabs::new("environments-view", tabs, chosen)
                    .fit(true)
                    .aria_label(copy::SHOW_AS)
                    .on_change(move |id, _, cx| {
                        let shows_map = id == "map";
                        let _ = this.update(cx, |this, cx| {
                            this.shows_map = Some(shows_map);
                            cx.notify();
                        });
                    }),
            );
        }
        if self.is_map
            && let Some((map, _)) = &self.fleet
        {
            let map = map.clone();
            let details = self.fleet_details(&map, theme, cx);
            return section.child(map).child(details);
        }
        let mut saved = places.iter().filter(|it| it.is_saved).peekable();
        if saved.peek().is_none() {
            return section.child(
                SettingsRow::new("environments-empty", copy::ADD)
                    .description(copy::ADD_DESCRIPTION),
            );
        }
        saved.fold(section, |section, place| {
            section.child(self.environment(place, theme, cx))
        })
    }

    fn environment(&self, place: &Place, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let (key, label) = (&place.key, &place.label);
        let is_on = place.status.is_some();
        let unsupported = place.state.as_ref().is_some_and(is_unsupported);
        let (state, is_fault) = if unsupported {
            (copy::UNSUPPORTED.to_owned(), false)
        } else {
            status(place.status.as_ref())
        };
        // The route in use is the one the row talks about.
        let active = place.active.clone().filter(|_| place.is_connected());
        let address = active.or_else(|| place.routes.first().cloned());
        let address = address.unwrap_or_default();
        let diagnosis = place.diagnosis();
        // The headline below names the failure in full.
        let state = diagnosis.is_none().then_some(state);
        let secured = place.is_connected().then(|| security(&address)).flatten();
        let shown = match address.strip_prefix("ssh://") {
            Some(host) => format!("SSH {host}"),
            None => address,
        };
        let said: Vec<&str> = [Some(shown.as_str()), state.as_deref(), secured]
            .into_iter()
            .flatten()
            .collect();
        let said = said.join(" · ");
        let (routes, permissions) = (self.shows_routes(key), self.permissions_open.contains(key));
        let subtitle = div()
            .flex()
            .items_center()
            .gap_1()
            .min_w_0()
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .when(is_fault && diagnosis.is_none(), |it| {
                        it.text_color(theme.colors.destructive)
                    })
                    .child(said),
            )
            .child("·")
            .child(fold_button(
                format!("routes-{key}"),
                routes_label(place.routes.len()),
                routes,
                theme,
                cx.listener({
                    let key = key.clone();
                    move |this, _: &ClickEvent, _, cx| this.toggle_routes(&key, cx)
                }),
            ))
            .child("·")
            .child(fold_button(
                format!("permissions-{key}"),
                copy::PERMISSIONS.into(),
                permissions,
                theme,
                cx.listener({
                    let key = key.clone();
                    move |this, _: &ClickEvent, _, cx| this.toggle_permissions(&key, cx)
                }),
            ));
        let this = cx.weak_entity();
        let switched = key.clone();
        let hint = if is_on {
            copy::SWITCH_OFF
        } else {
            copy::SWITCH_ON
        };
        let controls = div()
            .flex()
            .flex_none()
            .items_center()
            .gap_1()
            .child(
                Switch::new(format!("enabled-{key}"))
                    .size(SwitchSize::Sm)
                    .checked(is_on)
                    .tooltip(hint)
                    .aria_label(format!("{hint} {label}"))
                    .on_change(move |enabled, _, cx| {
                        let _ = this.update(cx, |this, cx| {
                            this.set_enabled(&switched, *enabled, cx);
                        });
                    }),
            )
            .child(self.menu(place, cx));
        let kind = machine_kind(place.config.as_deref());
        row(&kind, label, !is_on, subtitle, theme)
            .child(controls)
            .children(diagnosis.map(|it| self.diagnosis(place, it, theme, cx)))
            .when(routes || permissions, |it| {
                it.child(
                    div()
                        .w_full()
                        .pl(px(28.))
                        .when(routes, |it| it.child(self.routes(place, theme, cx)))
                        .when(permissions, |it| {
                            it.child(permission_list(
                                place.is_connected(),
                                self.permissions.get(key),
                                theme,
                            ))
                        }),
                )
            })
    }

    /// `ConnectionDiagnosisSummary` and, opened, `ConnectionDiagnosisPanel`.
    fn diagnosis(
        &self,
        place: &Place,
        diagnosis: Diagnosis,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let key = &place.key;
        let is_open = self.diagnosis_open.contains(key);
        let (retry_at, attempt) = place
            .state
            .as_ref()
            .map_or((None, 0), |state| (state.retry_at, state.attempt));
        let progress = [
            retry_at.map(|at| retrying(at, self.now)),
            (attempt > 0).then(|| copy::attempt(attempt)),
        ];
        let progress = progress.into_iter().flatten();
        let toggled = key.clone();
        let is_waiting = place.state.as_ref().is_some_and(waits_for_approval);
        div()
            .w_full()
            .pl(px(28.))
            .text_xs()
            .child(
                div()
                    .text_color(if is_waiting {
                        theme.colors.muted_foreground
                    } else {
                        theme.colors.destructive
                    })
                    .child(diagnosis.headline.clone()),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1()
                    .text_color(theme.colors.muted_foreground)
                    .children(progress.map(|it| format!("{it} ·")))
                    .child(fold_button(
                        format!("diagnosis-{key}"),
                        copy::DETAILS.into(),
                        is_open,
                        theme,
                        cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.toggle_diagnosis(&toggled, cx);
                        }),
                    )),
            )
            .when(is_open, |it| {
                it.child(self.diagnosis_panel(place, diagnosis, theme, cx))
            })
    }

    fn diagnosis_panel(
        &self,
        place: &Place,
        diagnosis: Diagnosis,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let (foreground, muted) = (theme.colors.foreground, theme.colors.muted_foreground);
        let failed = theme.colors.destructive;
        let hops = diagnosis.hops.iter().map(|(label, hop)| {
            let (mark, note, color) = match hop {
                Hop::Failed => ("✕", copy::FAILED, failed),
                Hop::Unchecked => ("–", copy::NOT_CHECKED, muted),
            };
            div()
                .flex()
                .gap_2()
                .text_color(color)
                .child(div().w_3().text_center().child(mark))
                .child(label.clone())
                .child(note)
        });
        let steps = diagnosis
            .steps
            .iter()
            .enumerate()
            .map(|(at, step)| div().pl_1().child(format!("{}. {step}", at + 1)));
        let facts = diagnosis.facts.iter().map(|(label, value)| {
            div()
                .flex()
                .gap_3()
                .child(div().flex_none().w(px(96.)).child(*label))
                .child(
                    div()
                        .min_w_0()
                        .flex_1()
                        .text_color(foreground)
                        .child(value.clone()),
                )
        });
        let (key, text) = (place.key.clone(), diagnosis.text(&place.label));
        let action = |id: String, label: &'static str| {
            Button::new(id)
                .label(label)
                .variant(ButtonVariant::Outline)
                .size(ButtonSize::Xs)
        };
        div()
            .flex()
            .flex_col()
            .gap_3()
            .mt_2()
            .pt_2()
            .border_t_1()
            .border_color(theme.colors.border.opacity(0.5))
            .child(div().flex().flex_col().gap_0p5().children(hops))
            .child(
                div()
                    .text_color(muted)
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(foreground)
                            .child(copy::WHAT_TO_TRY),
                    )
                    .children(steps),
            )
            .child(
                div()
                    .font_family(theme.typography.code_font_family.clone())
                    .text_color(muted)
                    .children(facts),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap_2()
                    .child(
                        action(format!("retry-{key}"), copy::RETRY_NOW).on_click(cx.listener(
                            move |this, _: &ClickEvent, _, cx| {
                                this.retry(&key, cx);
                            },
                        )),
                    )
                    .child(
                        action(
                            format!("copy-diagnosis-{}", place.key),
                            copy::COPY_DIAGNOSTICS,
                        )
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(text.clone()));
                        }),
                    ),
            )
    }

    fn menu(&self, place: &Place, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let this = cx.weak_entity();
        let (key, label) = (place.key.clone(), place.label.clone());
        let icons = IconMenu {
            key: key.clone(),
            chosen: machine_kind(place.config.as_deref()),
            detected: place
                .config
                .as_deref()
                .and_then(detected_kind)
                .map(str::to_owned),
            lock: if !place.is_connected() {
                Some(copy::ICON_OFFLINE)
            } else {
                (!place.holds(SETTINGS_WRITE)).then_some(copy::ICON_REFUSED)
            },
        };
        let routes = if self.shows_routes(&key) {
            copy::HIDE_ROUTES
        } else {
            copy::ROUTES
        };
        let mcp = place.address.as_deref().map(mcp_url);
        KitButton::new(ElementId::Name(format!("more-{key}").into()))
            .ghost()
            .xsmall()
            .icon(IconName::Ellipsis)
            .accessibility_label(copy::more_actions(&label))
            .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, window, cx| {
                let act = |act: fn(&mut Self, String, String, &mut Context<Self>)| {
                    let (this, key, label) = (this.clone(), key.clone(), label.clone());
                    move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                        let _ = this.update(cx, |this, cx| {
                            act(this, key.clone(), label.clone(), cx);
                        });
                    }
                };
                let (icons, screen) = (icons.clone(), this.clone());
                let menu = menu
                    .submenu(copy::ICON, window, cx, move |menu, _, _| {
                        icons.fill(menu, &screen)
                    })
                    .item(
                        PopupMenuItem::new(routes)
                            .icon(IconName::Route)
                            .on_click(act(|this, key, _, cx| this.toggle_routes(&key, cx))),
                    );
                let menu = match mcp.clone() {
                    None => menu,
                    Some(url) => {
                        let this = this.clone();
                        menu.item(PopupMenuItem::new(copy::COPY_MCP_URL).on_click(
                            move |_, _, cx| {
                                let _ =
                                    this.update(cx, |this, cx| this.copy_mcp_url(url.clone(), cx));
                            },
                        ))
                    }
                };
                menu.separator()
                    .item(PopupMenuItem::new(copy::REMOVE_MENU).on_click(act(
                        |this, key, label, cx| {
                            this.question = Some(Question::Remove { key, label });
                            cx.notify();
                        },
                    )))
            })
    }

    fn linked(
        &self,
        place: &Place,
        is_named: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> SettingsSection {
        let key = &place.key;
        let title = if is_named {
            format!("{} · {}", copy::LINKED, place.label)
        } else {
            copy::LINKED.to_owned()
        };
        let mut section = SettingsSection::new(format!("linked-{key}"), title);
        let can_link = place.holds(ACCESS_WRITE);
        if can_link {
            let source = place.clone();
            section = section.header_action(
                Button::new(format!("link-{key}"))
                    .icon(IconName::Plus)
                    .label(copy::LINK)
                    .size(ButtonSize::Xs)
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.show_link(&source, None, window, cx);
                    })),
            );
        }
        let line = |title: &'static str| SettingsRow::new(format!("links-{key}"), title);
        match self.links.get(key) {
            None | Some(Links::Loading) => section.child(line(copy::LINKS_LOADING)),
            Some(Links::Failed(error)) => {
                section.child(line(copy::LINKS_FAILED).description(error.clone()))
            }
            Some(Links::Loaded(links)) if links.is_empty() => {
                section.child(line(copy::NO_LINKS).description(copy::NO_LINKS_NOTE))
            }
            Some(Links::Loaded(links)) => links.iter().fold(section, |section, link| {
                section.child(self.link(key, link, can_link, theme, cx))
            }),
        }
    }

    fn link(
        &self,
        key: &str,
        link: &Link,
        can_forget: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let (health, text) = link.health(self.now);
        let color = match health {
            Health::Good => theme.colors.success,
            Health::Expiring => theme.colors.warning,
            Health::Bad => theme.colors.destructive,
            Health::Silent => theme.colors.muted_foreground.opacity(0.3),
        };
        let access = copy::ACCESS
            .iter()
            .find(|(value, _, _)| *value == link.access)
            .map_or(link.access.as_str(), |(_, label, _)| label);
        let question = Question::Forget {
            key: key.to_owned(),
            environment_id: link.environment_id.clone(),
            label: link.label.clone(),
        };
        let busy = (key.to_owned(), link.environment_id.clone());
        let is_busy = self.forgetting.contains(&busy);
        let muted = || {
            div()
                .text_xs()
                .text_color(theme.colors.muted_foreground)
                .truncate()
        };
        div()
            .flex()
            .items_center()
            .gap_4()
            .px_4()
            .py_3()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1p5()
                            .min_h_5()
                            .child(div().flex_none().size_2().rounded_full().bg(color))
                            .child(
                                div()
                                    .text_sm()
                                    .font_weight(FontWeight::MEDIUM)
                                    .child(link.label.clone()),
                            ),
                    )
                    .child(muted().child(format!("{access} · {text}")))
                    .child(muted().opacity(0.8).child(link.urls.join(", "))),
            )
            .when(can_forget, |it| {
                it.child(
                    Button::new(format!("forget-{key}-{}", link.environment_id))
                        .label(if is_busy {
                            copy::FORGETTING
                        } else {
                            copy::FORGET
                        })
                        .variant(ButtonVariant::DestructiveOutline)
                        .size(ButtonSize::Xs)
                        .disabled(is_busy)
                        .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                            this.question = Some(question.clone());
                            cx.notify();
                        })),
                )
            })
    }

    /// `PullRequestRoutingSettings`
    fn sharing(&self, places: &[&Place], theme: &Theme, cx: &mut Context<Self>) -> SettingsSection {
        let held: Vec<Option<RoutingPermission>> = places
            .iter()
            .map(|place| Live::get(cx).and_then(|live| live.routing_permission(&place.key)))
            .collect();
        let named = |wanted| {
            let names: Vec<&str> = places
                .iter()
                .zip(&held)
                .filter(|(_, held)| **held == Some(wanted))
                .map(|(place, _)| place.label.as_str())
                .collect();
            (!names.is_empty()).then(|| names.join(", "))
        };
        let groups = [
            named(RoutingPermission::ReadWrite).map(|it| copy::read_and_act(&it)),
            named(RoutingPermission::Read).map(|it| copy::read_prs(&it)),
        ];
        let summary = groups.into_iter().flatten().collect::<Vec<_>>().join(" · ");
        let summary = if summary.is_empty() {
            copy::OFF.to_owned()
        } else {
            summary
        };
        let is_open = self.sharing_open;
        let section = SettingsSection::new("pull-request-routing", copy::SHARING)
            .collapsible(true)
            .open(is_open)
            .header_action(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_xs()
                    .text_color(theme.colors.muted_foreground)
                    .when(!is_open, |it| it.child(summary))
                    .child(
                        IconButton::new(
                            "pull-request-routing-fold",
                            if is_open {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            },
                        )
                        .label(copy::SHARING)
                        .variant(ButtonVariant::GhostMuted)
                        .size(ButtonSize::IconXs)
                        .on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| {
                                this.sharing_open = !this.sharing_open;
                                cx.notify();
                            },
                        )),
                    ),
            )
            .child(
                div()
                    .px_4()
                    .py(px(10.))
                    .text_xs()
                    .text_color(theme.colors.muted_foreground)
                    .child(copy::SHARING_NOTE),
            );
        let this = cx.weak_entity();
        places
            .iter()
            .zip(held)
            .fold(section, |section, (place, held)| {
                let (this, key) = (this.clone(), place.key.clone());
                let value = match held {
                    None => "off",
                    Some(RoutingPermission::Read) => "read",
                    Some(RoutingPermission::ReadWrite) => "read-write",
                };
                let subtitle = div().child(place.address.clone().unwrap_or_default());
                let kind = machine_kind(place.config.as_deref());
                section.child(
                    row(&kind, &place.label, false, subtitle, theme).child(
                        Choice::new(format!("sharing-{}", place.key), value)
                            .options(copy::SHARING_CHOICES)
                            .aria_label(copy::sharing_label(&place.label))
                            .on_pick(move |value, _, cx| {
                                let permission = match value.as_ref() {
                                    "read" => Some(RoutingPermission::Read),
                                    "read-write" => Some(RoutingPermission::ReadWrite),
                                    _ => None,
                                };
                                let _ = this.update(cx, |this, cx| {
                                    this.share(&key, permission, cx);
                                });
                            }),
                    ),
                )
            })
    }

    fn share(&mut self, key: &str, permission: Option<RoutingPermission>, cx: &mut Context<Self>) {
        if let Err(error) = live::set_routing_permission(cx, key, permission) {
            self.notice = Some(Notice::error(copy::SHARING_FAILED, error));
        }
        cx.notify();
    }

    fn balancing(
        &self,
        places: &[Place],
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> SettingsSection {
        let preferences = Live::get(cx).map(|live| live.preferences().values());
        let read = |key: &str| preferences.map_or(Value::Null, |it| it[key].clone());
        let is_on = read("loadBalancingEnabled") == true;
        let weights = read("loadBalancingWeights");
        let summary = if is_on {
            places
                .iter()
                .filter_map(|it| {
                    let word = match load_preference(&weights, &it.environment_id) {
                        "100" => "prefer",
                        "25" => "less often",
                        "0" => "manual only",
                        _ => return None,
                    };
                    Some(format!("{} {word}", it.label))
                })
                .collect::<Vec<_>>()
                .join(" · ")
        } else {
            copy::OFF.to_owned()
        };
        let this = cx.weak_entity();
        let toggled = this.clone();
        let is_open = self.balance_open;
        let section = SettingsSection::new("load-balancing", copy::LOAD_BALANCING)
            .collapsible(true)
            .open(is_open)
            .header_action(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_xs()
                    .text_color(theme.colors.muted_foreground)
                    .when(!is_open, |it| it.child(summary))
                    .child(
                        Switch::new("load-balancing-enabled")
                            .checked(is_on)
                            .aria_label(copy::BALANCE_LABEL)
                            .on_change(move |enabled, _, cx| {
                                let enabled = json!(enabled);
                                let _ = toggled.update(cx, |this, cx| {
                                    this.save_preference("loadBalancingEnabled", enabled, cx);
                                });
                            }),
                    )
                    .child(
                        IconButton::new(
                            "load-balancing-fold",
                            if is_open {
                                IconName::ChevronDown
                            } else {
                                IconName::ChevronRight
                            },
                        )
                        .label(copy::LOAD_BALANCING)
                        .variant(ButtonVariant::GhostMuted)
                        .size(ButtonSize::IconXs)
                        .on_click(cx.listener(
                            |this, _: &ClickEvent, _, cx| {
                                this.balance_open = !this.balance_open;
                                cx.notify();
                            },
                        )),
                    ),
            )
            .child(
                div()
                    .px_4()
                    .py(px(10.))
                    .text_xs()
                    .text_color(theme.colors.muted_foreground)
                    .child(copy::BALANCE_NOTE),
            );
        places.iter().fold(section, |section, place| {
            let (this, id) = (this.clone(), place.environment_id.clone());
            let weights = weights.clone();
            let subtitle = div().child(place.address.clone().unwrap_or_default());
            section.child(
                row(
                    &machine_kind(place.config.as_deref()),
                    &place.label,
                    false,
                    subtitle,
                    theme,
                )
                .child(
                    Choice::new(
                        format!("load-{}", place.key),
                        load_preference(&weights, &place.environment_id),
                    )
                    .options(copy::WEIGHTS)
                    .disabled(!is_on)
                    .aria_label(copy::load_preference(&place.label))
                    .on_pick(move |value, _, cx| {
                        let mut weights = weights.clone();
                        if !weights.is_object() {
                            weights = json!({});
                        }
                        weights[&id] = json!(value.parse::<i64>().unwrap_or(50));
                        let _ = this.update(cx, |this, cx| {
                            this.save_preference("loadBalancingWeights", weights, cx);
                        });
                    }),
                ),
            )
        })
    }

    fn question(&self, question: &Question, cx: &mut Context<Self>) -> AlertDialog {
        let this = cx.weak_entity();
        let (title, note, confirm, is_destructive) = match question {
            Question::RemoveRoute { label, address, .. } => (
                copy::remove_route_question(label),
                Some(address.clone()),
                copy::CONFIRM,
                true,
            ),
            Question::LocalEnvironment { turns_on: false } => (
                copy::TURN_OFF_QUESTION.to_owned(),
                Some(copy::TURN_OFF_NOTE.to_owned()),
                copy::TURN_OFF,
                true,
            ),
            Question::LocalEnvironment { turns_on: true } => (
                copy::TURN_ON_QUESTION.to_owned(),
                Some(copy::TURN_ON_NOTE.to_owned()),
                copy::TURN_ON,
                false,
            ),
            Question::Remove { label, .. } => (
                copy::remove_question(label),
                Some(copy::REMOVE_NOTE.to_owned()),
                copy::CONFIRM,
                true,
            ),
            Question::Forget { label, .. } => {
                (copy::forget_question(label), None, copy::CONFIRM, true)
            }
        };
        let mut dialog = AlertDialog::new("connections-question")
            .open(true)
            .title(title)
            .cancel_label(copy::CANCEL)
            .confirm_label(confirm)
            .destructive(is_destructive)
            .on_open_change(move |is_open, _, cx| {
                let _ = this.update(cx, |this, cx| {
                    if !is_open {
                        this.question = None;
                        cx.notify();
                    }
                });
            })
            .on_confirm(cx.listener(|this, _: &ClickEvent, _, cx| this.answer(cx)));
        if let Some(note) = note {
            dialog = dialog.description(note);
        }
        dialog
    }
}

/// The choices of the "Icon" submenu.
#[derive(Clone)]
struct IconMenu {
    key: String,
    chosen: String,
    detected: Option<String>,
    lock: Option<&'static str>,
}

impl IconMenu {
    fn fill(&self, menu: PopupMenu, screen: &WeakEntity<ConnectionsScreen>) -> PopupMenu {
        let menu = match self.lock {
            Some(lock) => menu.label(lock).separator(),
            None => menu,
        };
        let detected = self.detected.as_deref().unwrap_or("server");
        KINDS.iter().fold(menu, |menu, (kind, label)| {
            let is_detected = *kind == detected;
            let label = match (is_detected, &self.detected) {
                (false, _) => (*label).to_owned(),
                (true, Some(_)) => format!("{label} · {}", copy::DETECTED),
                (true, None) => format!("{label} · {}", copy::DEFAULT),
            };
            let (screen, key) = (screen.clone(), self.key.clone());
            menu.item(
                PopupMenuItem::new(label)
                    .icon(machine_icon(kind))
                    .checked(*kind == self.chosen)
                    .disabled(self.lock.is_some())
                    .on_click(move |_, _, cx| {
                        let kind = (!is_detected).then_some(*kind);
                        let _ = screen.update(cx, |this, cx| {
                            this.set_icon(key.clone(), kind, cx);
                        });
                    }),
            )
        })
    }
}

/// `EnvironmentRow`: the machine and its name; controls and details are added after it.
fn row(kind: &str, label: &str, is_dimmed: bool, subtitle: Div, theme: &Theme) -> Div {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_x_3()
        .px_4()
        .py(px(10.))
        .child(
            Icon::new(machine_icon(kind))
                .size_4()
                .flex_none()
                .text_color(theme.colors.muted_foreground)
                .when(is_dimmed, |it| it.opacity(0.6)),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(200.))
                .when(is_dimmed, |it| it.opacity(0.6))
                .child(
                    div()
                        .truncate()
                        .text_sm()
                        .font_weight(FontWeight::MEDIUM)
                        .child(label.to_owned()),
                )
                .child(subtitle.text_xs().text_color(theme.colors.muted_foreground)),
        )
}

fn fold_button(
    id: String,
    label: SharedString,
    is_open: bool,
    theme: &Theme,
    on_click: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let foreground = theme.colors.foreground;
    div()
        .id(ElementId::Name(id.into()))
        .role(Role::Button)
        .aria_label(label.clone())
        .aria_expanded(is_open)
        .flex()
        .flex_none()
        .items_center()
        .gap_0p5()
        .rounded(px(4.))
        .cursor_pointer()
        .tab_index(0)
        .focus_visible(|it| it.text_color(foreground).underline())
        .hover(|it| it.text_color(foreground))
        .child(label)
        .child(
            Icon::new(if is_open {
                IconName::ChevronDown
            } else {
                IconName::ChevronRight
            })
            .size_3(),
        )
        .on_click(on_click)
}

fn permission_list(is_connected: bool, state: Option<&Permissions>, theme: &Theme) -> Div {
    let muted = theme.colors.muted_foreground;
    let list = div()
        .flex()
        .flex_col()
        .gap_2()
        .mt_2()
        .pt_2()
        .border_t_1()
        .border_color(theme.colors.border.opacity(0.5))
        .text_xs();
    let said = |text: &'static str| div().text_color(muted).child(text);
    if !is_connected {
        return list.child(said(copy::PERMISSIONS_OFFLINE));
    }
    let held = match state {
        None | Some(Permissions::Checking) => return list.child(said(copy::PERMISSIONS_CHECKING)),
        Some(Permissions::Rejected) => return list.child(said(copy::PERMISSIONS_REJECTED)),
        Some(Permissions::Failed) => return list.child(said(copy::PERMISSIONS_FAILED)),
        Some(Permissions::Granted(held)) => held,
    };
    let entry = |(scope, title): &(&str, &'static str)| {
        let is_held = held.iter().any(|it| it == scope);
        div()
            .flex()
            .justify_between()
            .gap_3()
            .w(relative(0.48))
            .child(*title)
            .child(
                div()
                    .flex_none()
                    .when(!is_held, |it| it.text_color(muted))
                    .child(if is_held {
                        copy::ALLOWED
                    } else {
                        copy::NOT_GRANTED
                    }),
            )
    };
    list.child(said(copy::PERMISSIONS_NOTE)).child(
        div()
            .flex()
            .flex_wrap()
            .justify_between()
            .gap_y_1()
            .children(copy::SCOPES.iter().map(entry)),
    )
}

impl Render for ConnectionsScreen {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The closed sections open when a search leads to them.
        self.sharing_open |= settings_target::wants(&["pull-request-routing"], cx);
        self.balance_open |= settings_target::wants(&["load-balancing"], cx);
        let theme = Theme::installed(cx).clone();
        let places = self.places(cx);
        let has_room = window.viewport_size().width >= px(MAP_WIDTH);
        let is_map = has_room && self.shows_map.unwrap_or(true);
        if is_map != self.is_map {
            self.is_map = is_map;
            self.routes_open.clear();
        }
        if is_map {
            self.show_map(&places, window, cx);
        }
        let mut page = SettingsPageContainer::new("connections");
        if let Some(notice) = &self.notice {
            page = page.child(notice.alert(cx.listener(|this, _: &ClickEvent, _, cx| {
                this.notice = None;
                cx.notify();
            })));
        }
        if let Some(is_on) = own_server::local_environment(cx) {
            page = page.child(self.this_app(is_on, cx));
        }
        page = page.child(self.environments(&places, has_room, &theme, cx));
        let sources: Vec<&Place> = places.iter().filter(|it| it.shows_links()).collect();
        for source in sources.iter().filter(|_| !is_map) {
            page = page.child(self.linked(source, sources.len() > 1, &theme, cx));
        }
        if places.len() > 1 {
            page = page.child(self.balancing(&places, &theme, cx));
        }
        let shared: Vec<&Place> = places
            .iter()
            .filter(|it| it.status.is_some() && !it.state.as_ref().is_some_and(is_unsupported))
            .collect();
        if shared.len() > 1 {
            page = page.child(self.sharing(&shared, &theme, cx));
        }
        let adding = self.adding.as_ref().map(|(form, _)| {
            let this = cx.weak_entity();
            Dialog::new("add-environment")
                .open(true)
                .title(copy::ADD_TITLE)
                .description(copy::ADD_DESCRIPTION)
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap_4()
                        .px_6()
                        .pb_6()
                        .child(
                            div()
                                .flex()
                                .flex_col()
                                .gap_0p5()
                                .child(
                                    div()
                                        .text_sm()
                                        .font_weight(FontWeight::MEDIUM)
                                        .child(copy::REMOTE_LINK),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .text_color(theme.colors.muted_foreground)
                                        .child(copy::REMOTE_LINK_NOTE),
                                ),
                        )
                        .child(form.clone()),
                )
                .on_open_change(move |is_open, _, cx| {
                    let _ = this.update(cx, |this, cx| {
                        let is_adding = this
                            .adding
                            .as_ref()
                            .is_some_and(|(form, _)| form.read(cx).is_adding());
                        if !is_open && !is_adding {
                            this.adding = None;
                            cx.notify();
                        }
                    });
                })
        });
        let question = self.question.clone();
        div()
            .relative()
            .size_full()
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground)
            .child(
                div()
                    .id("settings-connections")
                    .size_full()
                    .overflow_y_scroll()
                    .child(page),
            )
            .children(adding)
            .children(self.linking.as_ref().map(|(dialog, _)| dialog.clone()))
            .children(self.several.as_ref().map(|(dialog, _)| dialog.clone()))
            .children(question.map(|question| self.question(&question, cx)))
    }
}

/// Recorded answers of two servers, for the pictures and the tests.
impl ConnectionsScreen {
    pub fn recorded(cx: &mut Context<Self>) -> Self {
        let mut this = Self::new(cx);
        let recorded: Value =
            serde_json::from_str(include_str!("fixture.json")).unwrap_or_default();
        let place = |key: &str, address: &str, status, config: &Value, label: &str| Place {
            key: key.to_owned(),
            environment_id: format!("environment-{key}"),
            label: label.to_owned(),
            address: Some(address.to_owned()),
            routes: vec![address.to_owned()],
            active: Some(address.to_owned()),
            refused: Vec::new(),
            is_saved: key != LOCAL_ENVIRONMENT,
            status,
            state: None,
            config: (!config.is_null()).then(|| Arc::new(config.clone())),
            permission: PermissionStatus::Unknown,
        };
        let mut places = vec![
            place(
                LOCAL_ENVIRONMENT,
                "http://127.0.0.1:3773",
                Some(ConnectionStatus::Connected),
                &recorded["configs"][0],
                "Workstation",
            ),
            place(
                "vps",
                "http://100.64.0.7:3773",
                Some(ConnectionStatus::Connected),
                &recorded["configs"][1],
                "Build server",
            ),
            place(
                "laptop",
                "http://192.168.1.20:3773",
                Some(ConnectionStatus::Offline {
                    reason: "Connection refused".to_owned(),
                    retry_at_ms: None,
                }),
                &Value::Null,
                "Travel laptop",
            ),
            place(
                "old",
                "http://192.168.1.31:3773",
                None,
                &Value::Null,
                "Old desktop",
            ),
        ];
        places[2].state = Some(SupervisorConnectionState {
            desired: true,
            network: NetworkStatus::Unknown,
            phase: SupervisorConnectionPhase::Backoff,
            stage: None,
            attempt: 3,
            generation: 0,
            last_failure: Some(ConnectionAttemptError::Transient {
                reason: ConnectionTransientReason::Network,
                detail: "Connection refused".to_owned(),
            }),
            retry_at: None,
            refused_route_ids: Vec::new(),
        });
        this.recorded = Some(places);
        this.diagnosis_open.insert("laptop".to_owned());
        this.now =
            ortres_shared::date_parse::date_parse("2026-09-03T12:00:00.000Z").unwrap_or_default();
        let links = serde_json::from_value(recorded["links"].clone()).unwrap_or_default();
        this.links
            .insert(LOCAL_ENVIRONMENT.to_owned(), Links::Loaded(links));
        this.permissions_open.insert("vps".to_owned());
        if let Scopes::Granted(scopes) = session_scopes(&recorded["session"]) {
            this.permissions
                .insert("vps".to_owned(), Permissions::Granted(scopes));
        }
        this
    }

    pub fn with_add(mut self, window: &mut Window, cx: &mut Context<Self>) -> Self {
        self.show_add(None, None, window, cx);
        self
    }

    pub fn with_list(mut self) -> Self {
        self.shows_map = Some(false);
        self
    }

    pub fn with_several(mut self, cx: &mut Context<Self>) -> Self {
        if let Some(source) = self.places(cx).first() {
            self.show_several(source, &["environment-vps".to_owned()], false, cx);
        }
        self
    }

    pub fn with_link(mut self, window: &mut Window, cx: &mut Context<Self>) -> Self {
        if let Some(source) = self.places(cx).first() {
            self.show_link(source, None, window, cx);
        }
        self
    }
}

pub const SCREEN_ID: &str = "S2";
pub const IMPLEMENTED: bool = true;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut Window,
    cx: &mut Context<crate::shell::Shell>,
) -> AnyElement {
    shell.view("main", SCREEN_ID, window, cx, |_, cx| {
        ConnectionsScreen::new(cx)
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "tests.rs"]
mod tests;
