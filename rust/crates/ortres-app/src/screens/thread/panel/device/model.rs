//! The device tab's rules without drawing: what the server's `DeviceServiceState` means and how a
//! touch reaches the simulator.

use ortres_client::connection::Orientation;
use serde_json::Value;

use super::strings;

fn text(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn flag(value: &Value, key: &str) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn list<'a>(value: &'a Value, key: &str) -> impl Iterator<Item = &'a Value> {
    value
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Device {
    pub host_id: String,
    pub id: String,
    pub ios: bool,
    pub name: String,
    pub version: String,
    pub booted: bool,
}

impl Device {
    fn read(value: &Value) -> Self {
        Self {
            host_id: text(value, "hostId"),
            id: text(value, "id"),
            ios: text(value, "platform") == "ios",
            name: text(value, "name"),
            version: text(value, "version"),
            booted: flag(value, "booted"),
        }
    }

    pub fn platform(&self) -> &'static str {
        if self.ios { "ios" } else { "android" }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Host {
    pub id: String,
    pub label: String,
    pub kind: String,
    /// Each platform, whether it is there, and why not.
    pub platforms: Vec<(bool, bool, Option<String>)>,
    pub has_agent_tools: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct HostStatus {
    pub status: String,
    pub detail: Option<String>,
    pub incomplete_ios: bool,
    pub incomplete_android: bool,
}

/// `DeviceServiceState`
#[derive(Clone, Debug, PartialEq, Eq, Default)]
pub struct State {
    pub hosts: Vec<Host>,
    pub status: String,
    pub detail: Option<String>,
    pub statuses: Vec<(String, HostStatus)>,
    pub devices: Vec<Device>,
    /// Thread, host, device and when it was opened.
    pub sessions: Vec<(String, String, String, String)>,
    /// Thread and name of each device that boots.
    pub booting: Vec<(String, String)>,
    pub onboarded: bool,
    pub agent_access: bool,
}

impl State {
    pub fn read(value: &Value) -> Self {
        let hosts = ["hosts", "easHosts", "simlockHosts"]
            .iter()
            .flat_map(|key| list(value, key))
            .map(|host| Host {
                id: text(host, "id"),
                label: text(host, "label"),
                kind: text(host, "kind"),
                platforms: list(host, "platforms")
                    .map(|platform| {
                        (
                            text(platform, "platform") == "ios",
                            flag(platform, "available"),
                            platform
                                .get("reason")
                                .and_then(Value::as_str)
                                .map(str::to_owned),
                        )
                    })
                    .collect(),
                has_agent_tools: flag(host, "agentDeviceInstalled"),
            })
            .collect();
        let statuses = value
            .get("hostStatuses")
            .and_then(Value::as_object)
            .into_iter()
            .flatten()
            .map(|(id, status)| {
                let incomplete = |platform: &str| {
                    list(status, "incompletePlatforms").any(|held| held.as_str() == Some(platform))
                };
                let held = HostStatus {
                    status: text(status, "status"),
                    detail: status
                        .get("detail")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    incomplete_ios: incomplete("ios"),
                    incomplete_android: incomplete("android")
                        || flag(status, "androidDiscoveryIncomplete"),
                };
                (id.clone(), held)
            })
            .collect();
        Self {
            hosts,
            status: text(value, "hostStatus"),
            detail: value
                .get("hostStatusDetail")
                .and_then(Value::as_str)
                .map(str::to_owned),
            statuses,
            devices: list(value, "devices").map(Device::read).collect(),
            sessions: list(value, "sessions")
                .map(|session| {
                    (
                        text(session, "threadId"),
                        text(session, "hostId"),
                        text(session, "deviceId"),
                        text(session, "openedAt"),
                    )
                })
                .collect(),
            booting: list(value, "bootingDevices")
                .map(|device| (text(device, "threadId"), text(device, "name")))
                .collect(),
            onboarded: flag(value, "onboardingCompleted"),
            agent_access: flag(value, "agentAccessEnabled"),
        }
    }

    pub fn host(&self, id: &str) -> Option<&Host> {
        self.hosts.iter().find(|host| host.id == id)
    }

    fn status_of(&self, host_id: &str) -> Option<&HostStatus> {
        self.statuses
            .iter()
            .find(|(id, _)| id == host_id)
            .map(|(_, status)| status)
    }

    pub fn device(&self, host_id: &str, id: &str) -> Option<&Device> {
        self.devices
            .iter()
            .find(|device| device.host_id == host_id && device.id == id)
    }

    pub fn is_enabled(&self) -> bool {
        self.status != "disabled"
    }

    /// `deviceHubReadiness`: whether a hub answers, and whether one is on its way.
    pub fn readiness(&self) -> (bool, bool) {
        let mut all = std::iter::once(self.status.as_str())
            .chain(self.statuses.iter().map(|(_, it)| it.status.as_str()));
        let ready = all.clone().any(|status| status == "ready");
        let busy = !ready && all.any(|status| matches!(status, "installing" | "starting"));
        (ready, busy)
    }

    pub fn is_android_uncertain(&self) -> bool {
        self.statuses
            .iter()
            .any(|(_, it)| it.status == "ready" && it.incomplete_android)
    }

    /// The device this thread opened last.
    pub fn latest_session(&self, thread_id: &str) -> Option<(String, String)> {
        self.sessions
            .iter()
            .filter(|session| session.0 == thread_id)
            .max_by(|a, b| a.3.cmp(&b.3))
            .map(|session| (session.1.clone(), session.2.clone()))
    }

    pub fn has_session(&self, thread_id: &str, host_id: &str, device_id: &str) -> bool {
        self.sessions
            .iter()
            .any(|it| it.0 == thread_id && it.1 == host_id && it.2 == device_id)
    }

    /// `groupDevices`: iOS before Android, running ones first, then by name.
    pub fn grouped(&self) -> Vec<(bool, Vec<&Device>)> {
        [true, false]
            .into_iter()
            .filter_map(|ios| {
                let mut devices: Vec<&Device> = self
                    .devices
                    .iter()
                    .filter(|device| device.ios == ios)
                    .collect();
                devices.sort_by(|a, b| b.booted.cmp(&a.booted).then_with(|| a.name.cmp(&b.name)));
                (!devices.is_empty()).then_some((ios, devices))
            })
            .collect()
    }

    /// `platformSetupStatus`
    pub fn platform_status(&self, ios: bool) -> (bool, String) {
        let name = if ios { "iOS" } else { "Android" };
        let has_devices = self.devices.iter().any(|device| device.ios == ios);
        if !ios && !has_devices && self.is_android_uncertain() {
            return (false, strings::ANDROID_INCOMPLETE.to_owned());
        }
        let found = || {
            self.hosts.iter().flat_map(|host| {
                host.platforms
                    .iter()
                    .filter(|platform| platform.0 == ios)
                    .map(move |platform| (host, platform))
            })
        };
        let supporting: Vec<&Host> = found()
            .filter(|(_, platform)| platform.1)
            .map(|(host, _)| host)
            .collect();
        if supporting.is_empty() {
            let reason = found().next().and_then(|(_, platform)| platform.2.clone());
            let words = reason.unwrap_or_else(|| strings::NOT_DETECTED.replace("{platform}", name));
            return (false, words);
        }
        let ready: Vec<&&Host> = supporting
            .iter()
            .filter(|host| {
                self.status_of(&host.id)
                    .is_some_and(|it| it.status == "ready")
                    || (host.kind == "local" && self.status == "ready")
            })
            .collect();
        if !ready.is_empty() && !has_devices {
            let incomplete = ready.iter().any(|host| {
                self.status_of(&host.id).is_some_and(|it| {
                    if ios {
                        it.incomplete_ios
                    } else {
                        it.incomplete_android
                    }
                })
            });
            let words = if incomplete {
                strings::NOT_LISTED.replace("{platform}", name)
            } else if ios {
                strings::NO_IOS_RUNTIME.to_owned()
            } else {
                strings::NO_ANDROID_DEVICE.to_owned()
            };
            return (false, words);
        }
        let remote = supporting
            .iter()
            .all(|host| host.kind != "local")
            .then(|| supporting[0]);
        let words = match remote {
            Some(host) if host.kind == "eas" => {
                let words = if ios {
                    strings::EAS_IOS
                } else {
                    strings::EAS_ANDROID
                };
                words.replace("{host}", &host.label)
            }
            Some(host) => {
                let words = if ios {
                    strings::IOS_ON
                } else {
                    strings::ANDROID_ON
                };
                words.replace("{host}", &host.label)
            }
            None if ios => strings::IOS_HERE.to_owned(),
            None => strings::ANDROID_HERE.to_owned(),
        };
        (true, words)
    }
}

/// The turn after this one, the order of the rotate button.
pub fn next_orientation(orientation: Orientation) -> Orientation {
    match orientation {
        Orientation::Portrait => Orientation::LandscapeLeft,
        Orientation::LandscapeLeft => Orientation::UpsideDown,
        Orientation::UpsideDown => Orientation::LandscapeRight,
        Orientation::LandscapeRight => Orientation::Portrait,
    }
}

pub fn orientation_name(orientation: Orientation) -> &'static str {
    match orientation {
        Orientation::Portrait => "portrait",
        Orientation::LandscapeLeft => "landscape_left",
        Orientation::UpsideDown => "portrait_upside_down",
        Orientation::LandscapeRight => "landscape_right",
    }
}

/// The file a screenshot is saved as.
pub fn screenshot_name(device: &str, now_ms: u128) -> String {
    let plain = |it: char| if it.is_ascii_alphanumeric() { it } else { '-' };
    let name: String = device.chars().map(plain).collect();
    format!("{name}-{now_ms}.png")
}

/// `rawPoint`: a point of the picture as shown, in the upright framebuffer the simulator counts in.
pub fn raw_point(orientation: Orientation, (x, y): (f32, f32)) -> (f32, f32) {
    match orientation {
        Orientation::Portrait => (x, y),
        Orientation::LandscapeLeft => (y, 1. - x),
        Orientation::LandscapeRight => (1. - y, x),
        Orientation::UpsideDown => (1. - x, 1. - y),
    }
}

/// `hidUsageForCode`: the USB usage of a DOM key code.
pub fn hid_usage(code: &str) -> Option<u8> {
    if let Some(letter) = code.strip_prefix("Key") {
        let letter = letter.bytes().next()?;
        return letter.is_ascii_uppercase().then(|| 0x04 + letter - b'A');
    }
    if let Some(digit) = code.strip_prefix("Digit") {
        let digit = digit.parse::<u8>().ok()?;
        return Some(if digit == 0 { 0x27 } else { 0x1d + digit });
    }
    if let Some(number) = code.strip_prefix('F').and_then(|it| it.parse::<u8>().ok()) {
        return (1..=12).contains(&number).then(|| 0x39 + number);
    }
    Some(match code {
        "Enter" => 0x28,
        "Escape" => 0x29,
        "Backspace" => 0x2a,
        "Tab" => 0x2b,
        "Space" => 0x2c,
        "Minus" => 0x2d,
        "Equal" => 0x2e,
        "BracketLeft" => 0x2f,
        "BracketRight" => 0x30,
        "Backslash" => 0x31,
        "Semicolon" => 0x33,
        "Quote" => 0x34,
        "Backquote" => 0x35,
        "Comma" => 0x36,
        "Period" => 0x37,
        "Slash" => 0x38,
        "Insert" => 0x49,
        "Home" => 0x4a,
        "PageUp" => 0x4b,
        "Delete" => 0x4c,
        "End" => 0x4d,
        "PageDown" => 0x4e,
        "ArrowRight" => 0x4f,
        "ArrowLeft" => 0x50,
        "ArrowDown" => 0x51,
        "ArrowUp" => 0x52,
        _ => return None,
    })
}
