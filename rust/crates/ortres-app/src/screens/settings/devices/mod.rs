//! Settings → Devices: the hub and agent switches from `IntegrationsSettings.tsx` and the device
//! sources from `DeviceSourcesSettings.tsx` and the `*DeviceHostsSettings.logic.ts` files. State
//! is recorded fixture data and mutations go through one callback.

pub mod strings;
mod view;

use std::sync::Arc;

use gpui_kit::*;
use serde_json::{Value, json};

use crate::theme::Theme;

pub use strings as copy;
pub use view::DevicesScreen;

type OnMutation = Arc<dyn Fn(&Value) + Send + Sync>;

#[derive(Clone, Debug, PartialEq)]
pub struct SshHost {
    pub id: String,
    pub label: String,
    pub target: String,
    pub port: u16,
    pub identity_file: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EasHost {
    pub id: String,
    pub label: String,
    pub access_token: String,
    pub max_session_minutes: u32,
    pub idle_minutes: u32,
    pub max_concurrent_sessions: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SimlockHost {
    pub id: String,
    pub label: String,
    pub gateway_url: String,
    pub agent_token: String,
    pub max_leases: u32,
    pub max_lease_minutes: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HostEnvironment {
    pub id: String,
    pub label: String,
    pub hosts: Vec<SshHost>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PlatformState {
    pub platform: String,
    pub status: String,
    pub reason: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DeviceEnvironment {
    pub id: String,
    pub label: String,
    pub hosts: Vec<SshHost>,
    pub platforms: Vec<PlatformState>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DeviceHostGroup {
    pub host: SshHost,
    pub members: Vec<(String, String, SshHost)>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum LoadState {
    Loading,
    Failed,
    Disconnected,
    NoPermission,
    Ready,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DevicesModel {
    pub state: LoadState,
    pub can_write: bool,
    pub device_support: bool,
    pub agent_access: bool,
    pub environments: Vec<DeviceEnvironment>,
    pub eas_hosts: Vec<EasHost>,
    pub simlock_hosts: Vec<SimlockHost>,
}

impl Default for DevicesModel {
    fn default() -> Self {
        Self {
            state: LoadState::Ready,
            can_write: true,
            device_support: false,
            agent_access: false,
            environments: Vec::new(),
            eas_hosts: Vec::new(),
            simlock_hosts: Vec::new(),
        }
    }
}

impl DevicesModel {
    pub fn from_fixture(value: &Value) -> Self {
        let text = |value: &Value, key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let ssh = |value: &Value| SshHost {
            id: text(value, "id"),
            label: text(value, "label"),
            target: text(value, "target"),
            port: value.get("port").and_then(Value::as_u64).unwrap_or(22) as u16,
            identity_file: text(value, "identityFile"),
        };
        let state = match value.get("connection").and_then(Value::as_str) {
            Some("loading") => LoadState::Loading,
            Some("failed") => LoadState::Failed,
            Some("disconnected") => LoadState::Disconnected,
            _ if value.get("canManageAccess").and_then(Value::as_bool) == Some(false) => {
                LoadState::NoPermission
            }
            _ => LoadState::Ready,
        };
        let setting = |key: &str| {
            value
                .get("settings")
                .and_then(|settings| settings.get(key))
                .and_then(Value::as_bool)
                == Some(true)
        };
        Self {
            state,
            device_support: setting("enableDeviceSupport"),
            agent_access: setting("enableAgentDeviceAccess"),
            can_write: value
                .get("canWrite")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            environments: value
                .get("environments")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .map(|env| DeviceEnvironment {
                            id: text(env, "id"),
                            label: text(env, "label"),
                            hosts: env
                                .get("hosts")
                                .and_then(Value::as_array)
                                .map(|hosts| hosts.iter().map(ssh).collect())
                                .unwrap_or_default(),
                            platforms: env
                                .get("platforms")
                                .and_then(Value::as_array)
                                .map(|items| {
                                    items
                                        .iter()
                                        .map(|item| PlatformState {
                                            platform: text(item, "platform"),
                                            status: text(item, "status"),
                                            reason: item
                                                .get("reason")
                                                .and_then(Value::as_str)
                                                .map(str::to_owned),
                                        })
                                        .collect()
                                })
                                .unwrap_or_default(),
                        })
                        .collect()
                })
                .unwrap_or_default(),
            eas_hosts: value
                .get("easHosts")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .map(|item| EasHost {
                            id: text(item, "id"),
                            label: text(item, "label"),
                            access_token: String::new(),
                            max_session_minutes: item
                                .get("maxSessionMinutes")
                                .and_then(Value::as_u64)
                                .unwrap_or(30)
                                as u32,
                            idle_minutes: item
                                .get("idleMinutes")
                                .and_then(Value::as_u64)
                                .unwrap_or(10) as u32,
                            max_concurrent_sessions: item
                                .get("maxConcurrentSessions")
                                .and_then(Value::as_u64)
                                .unwrap_or(2)
                                as u32,
                        })
                        .collect()
                })
                .unwrap_or_default(),
            simlock_hosts: value
                .get("simlockHosts")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .map(|item| SimlockHost {
                            id: text(item, "id"),
                            label: text(item, "label"),
                            gateway_url: text(item, "gatewayUrl"),
                            agent_token: String::new(),
                            max_leases: item.get("maxLeases").and_then(Value::as_u64).unwrap_or(2)
                                as u32,
                            max_lease_minutes: item
                                .get("maxLeaseMinutes")
                                .and_then(Value::as_u64)
                                .unwrap_or(60)
                                as u32,
                        })
                        .collect()
                })
                .unwrap_or_default(),
            ..Self::default()
        }
    }

    pub fn recorded() -> Self {
        Self::from_fixture(&serde_json::from_str(include_str!("fixture.json")).unwrap_or(json!({})))
    }

    pub fn can_mutate(&self) -> bool {
        self.state == LoadState::Ready && self.can_write
    }

    pub fn mutate(&mut self, action: Value, on_mutation: &OnMutation) {
        if !self.can_mutate() {
            return;
        }
        match action.get("type").and_then(Value::as_str) {
            Some("updateSshHost") => {
                let Some(host) = action.get("host") else {
                    return;
                };
                if let Some(env) = self.environments.first_mut() {
                    let host = SshHost {
                        id: host
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        label: host
                            .get("label")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        target: host
                            .get("target")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        port: host.get("port").and_then(Value::as_u64).unwrap_or(22) as u16,
                        identity_file: host
                            .get("identityFile")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                    };
                    env.hosts = update_device_hosts(&env.hosts, host, false, None);
                }
            }
            Some("removeSshHost") => {
                let id = action
                    .get("id")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned();
                if let Some(env) = self.environments.first_mut() {
                    let host = SshHost {
                        id: id.clone(),
                        label: String::new(),
                        target: String::new(),
                        port: 22,
                        identity_file: String::new(),
                    };
                    env.hosts = update_device_hosts(&env.hosts, host.clone(), true, Some(host))
                        .into_iter()
                        .filter(|host| host.id != id)
                        .collect();
                }
            }
            Some("updateEasHost") => {
                if let Some(host) = action.get("host") {
                    let host = EasHost {
                        id: host
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        label: host
                            .get("label")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        access_token: host
                            .get("accessToken")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        max_session_minutes: host
                            .get("maxSessionMinutes")
                            .and_then(Value::as_u64)
                            .unwrap_or(30) as u32,
                        idle_minutes: host
                            .get("idleMinutes")
                            .and_then(Value::as_u64)
                            .unwrap_or(10) as u32,
                        max_concurrent_sessions: host
                            .get("maxConcurrentSessions")
                            .and_then(Value::as_u64)
                            .unwrap_or(2) as u32,
                    };
                    self.eas_hosts = update_eas_hosts(
                        &self.eas_hosts,
                        host,
                        action
                            .get("remove")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                        action
                            .get("keepToken")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                    );
                }
            }
            Some("updateSimlockHost") => {
                if let Some(host) = action.get("host") {
                    let host = SimlockHost {
                        id: host
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        label: host
                            .get("label")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        gateway_url: host
                            .get("gatewayUrl")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        agent_token: host
                            .get("agentToken")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        max_leases: host.get("maxLeases").and_then(Value::as_u64).unwrap_or(2)
                            as u32,
                        max_lease_minutes: host
                            .get("maxLeaseMinutes")
                            .and_then(Value::as_u64)
                            .unwrap_or(60) as u32,
                    };
                    self.simlock_hosts = update_simlock_hosts(
                        &self.simlock_hosts,
                        host,
                        action
                            .get("remove")
                            .and_then(Value::as_bool)
                            .unwrap_or(false),
                    );
                }
            }
            // `deviceEnvironment.configure`: turning devices off takes agent access with it.
            Some("configure") => {
                let input = |key: &str| {
                    action
                        .get("input")
                        .and_then(|input| input.get(key))
                        .and_then(Value::as_bool)
                };
                if let Some(enabled) = input("enabled") {
                    self.device_support = enabled;
                }
                if let Some(enabled) = input("agentAccessEnabled") {
                    self.agent_access = enabled;
                }
            }
            _ => return,
        }
        on_mutation(&action);
    }
}

/// `groupDeviceHosts`: only identical destinations combine; ambiguous identities return `None`.
pub fn group_device_hosts(environments: &[HostEnvironment]) -> Option<Vec<DeviceHostGroup>> {
    let mut groups: Vec<(String, DeviceHostGroup)> = Vec::new();
    let mut identities: Vec<(String, String)> = Vec::new();
    let mut configurations: Vec<(String, String)> = Vec::new();
    for environment in environments {
        let mut destinations = Vec::new();
        for host in &environment.hosts {
            let destination = json!([host.target, host.port, host.identity_file]).to_string();
            let configuration =
                json!([host.label, host.target, host.port, host.identity_file]).to_string();
            let previous = identities
                .iter()
                .find(|(id, _)| id == &host.id)
                .map(|(_, value)| value.clone());
            let target_configuration = configurations
                .iter()
                .find(|(target, _)| target == &host.target)
                .map(|(_, value)| value.clone());
            if destinations.contains(&destination)
                || previous
                    .as_ref()
                    .is_some_and(|value| value != &configuration)
                || target_configuration
                    .as_ref()
                    .is_some_and(|value| value != &configuration)
            {
                return None;
            }
            destinations.push(destination.clone());
            identities.push((host.id.clone(), configuration.clone()));
            configurations.push((host.target.clone(), configuration));
            let member = (
                environment.id.clone(),
                environment.label.clone(),
                host.clone(),
            );
            if let Some((_, group)) = groups.iter_mut().find(|(key, _)| key == &destination) {
                group.members.push(member);
            } else {
                groups.push((
                    destination,
                    DeviceHostGroup {
                        host: host.clone(),
                        members: vec![member],
                    },
                ));
            }
        }
    }
    Some(groups.into_iter().map(|(_, group)| group).collect())
}

/// `updateDeviceHosts`.
pub fn update_device_hosts(
    hosts: &[SshHost],
    host: SshHost,
    remove: bool,
    original: Option<SshHost>,
) -> Vec<SshHost> {
    let same_destination = |candidate: &SshHost, other: &SshHost| {
        candidate.target == other.target
            && candidate.port == other.port
            && candidate.identity_file == other.identity_file
    };
    let original = original.as_ref().unwrap_or(&host);
    let existing_id = hosts
        .iter()
        .find(|candidate| candidate.id == original.id)
        .map(|candidate| candidate.id.clone())
        .or_else(|| {
            let matches: Vec<&SshHost> = hosts
                .iter()
                .filter(|candidate| same_destination(candidate, original))
                .collect();
            if matches.len() > 1 {
                None
            } else {
                matches.first().map(|candidate| candidate.id.clone())
            }
        })
        .or_else(|| {
            if remove {
                None
            } else {
                hosts
                    .iter()
                    .find(|candidate| same_destination(candidate, &host))
                    .map(|candidate| candidate.id.clone())
            }
        });
    if remove {
        return hosts
            .iter()
            .filter(|candidate| Some(&candidate.id) != existing_id.as_ref())
            .cloned()
            .collect();
    }
    if let Some(id) = existing_id {
        return hosts
            .iter()
            .map(|candidate| {
                if candidate.id == id {
                    SshHost {
                        id: id.clone(),
                        ..host.clone()
                    }
                } else {
                    candidate.clone()
                }
            })
            .collect();
    }
    let mut next = hosts.to_vec();
    next.push(host);
    next
}

/// `updateEasDeviceHosts` (a saved redacted token is kept when `keep_token` is set).
pub fn update_eas_hosts(
    hosts: &[EasHost],
    host: EasHost,
    remove: bool,
    keep_token: bool,
) -> Vec<EasHost> {
    if remove {
        return hosts
            .iter()
            .filter(|candidate| candidate.id != host.id)
            .cloned()
            .collect();
    }
    let existing = hosts.iter().find(|candidate| candidate.id == host.id);
    let next = if keep_token {
        EasHost {
            access_token: existing
                .map(|candidate| candidate.access_token.clone())
                .unwrap_or_default(),
            ..host.clone()
        }
    } else {
        host.clone()
    };
    if existing.is_some() {
        hosts
            .iter()
            .map(|candidate| {
                if candidate.id == host.id {
                    next.clone()
                } else {
                    candidate.clone()
                }
            })
            .collect()
    } else {
        let mut next_hosts = hosts.to_vec();
        next_hosts.push(next);
        next_hosts
    }
}

/// `updateSimlockDeviceHosts`.
pub fn update_simlock_hosts(
    hosts: &[SimlockHost],
    host: SimlockHost,
    remove: bool,
) -> Vec<SimlockHost> {
    if remove {
        return hosts
            .iter()
            .filter(|candidate| candidate.id != host.id)
            .cloned()
            .collect();
    }
    if hosts.iter().any(|candidate| candidate.id == host.id) {
        hosts
            .iter()
            .map(|candidate| {
                if candidate.id == host.id {
                    host.clone()
                } else {
                    candidate.clone()
                }
            })
            .collect()
    } else {
        let mut next = hosts.to_vec();
        next.push(host);
        next
    }
}

/// `simlockDeviceHostProblem`: a label and a gateway origin are the shared draft checks.
pub fn simlock_host_problem(host: &SimlockHost) -> Option<&'static str> {
    if host.label.trim().is_empty() {
        return Some(copy::GIVE_LABEL);
    }
    if !(host.gateway_url.starts_with("http://") || host.gateway_url.starts_with("https://"))
        || host.gateway_url.trim().is_empty()
    {
        return Some(copy::GATEWAY_ORIGIN);
    }
    if !(1..=16).contains(&host.max_leases) || !(1..=24 * 60).contains(&host.max_lease_minutes) {
        return Some(copy::KEEP_LIMITS);
    }
    None
}

pub fn eas_session_limits(host: &EasHost) -> String {
    format!(
        "Up to {} sessions at once, each stopped after {} min or {} idle min",
        host.max_concurrent_sessions, host.max_session_minutes, host.idle_minutes
    )
}

pub fn simlock_lease_limits(host: &SimlockHost) -> String {
    format!(
        "Up to {} devices at once, each released after {} min",
        host.max_leases, host.max_lease_minutes
    )
}

pub fn open_screen(
    cx: &mut App,
    theme: Theme,
    model: DevicesModel,
    on_mutation: OnMutation,
) -> Task<Result<(AnyWindowHandle, Entity<DevicesScreen>)>> {
    gpui_kit::open_window(WindowOptions::default(), cx, move |_, cx| {
        let theme = theme.clone();
        let model = model.clone();
        let on_mutation = Arc::clone(&on_mutation);
        cx.new(move |_| DevicesScreen::new(theme, model, on_mutation))
    })
}

/// The screen is written against recorded data. It opens the web app until it reads the server.
pub const SCREEN_ID: &str = "S11";
pub const IMPLEMENTED: bool = false;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    crate::shell::render_placeholder(shell, window, cx)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "tests.rs"]
mod tests;
