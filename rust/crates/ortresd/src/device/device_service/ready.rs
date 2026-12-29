#![allow(dead_code)]

//! Port of `apps/server/src/device/DeviceService.ts` lines 340–910: publishing the state, host
//! readiness, listing devices, settings and opening a device.

use std::collections::HashSet;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

use futures::StreamExt as _;
use futures::future::join_all;
use ortres_shared::js_text::js_trim;
use regex::Regex;
use serde_json::{Map, Value, json};

use super::errors::{device_error, host_failure};
use super::{
    BoxError, DeviceAgentReadiness, DeviceError, DeviceReadiness, MakeWithHosts,
    read_device_settings, text,
};
use crate::device::agent_device_target::agent_device_session;
use crate::device::device_host::{
    DeviceHost, DeviceHostAgentReady, DeviceHostReady, DeviceOpenContext, HostDevice,
};
use crate::device::local_device_host::scope::PhaseCallback;

pub const LOCAL_DEVICE_HOST_ID: &str = "local";

/// How many hosts are asked at once.
const HOST_CONCURRENCY: usize = 4;

const HOST_CHANGED: &str = "Host configuration changed. Retry the operation.";
const FFMPEG_MISSING: &str = "Android emulator video needs working ffmpeg with the libx264 encoder. Install it on the device host's PATH or set SERVE_EMU_FFMPEG there, then retry opening the emulator. After changing PATH or SERVE_EMU_FFMPEG, turn device support off and on for SSH hosts, or restart the local environment server.";
const LIBX264_MISSING: &str = "Android emulator video needs the libx264 encoder. Install an ffmpeg build that includes libx264 on the device host, then retry opening the emulator. After changing PATH or SERVE_EMU_FFMPEG, turn device support off and on for SSH hosts, or restart the local environment server.";
/// Resolves the override on the device host the way its hub does.
const LIST_ENCODERS: &str = r#"const { spawnSync } = require("node:child_process");
  const result = spawnSync(process.env.SERVE_EMU_FFMPEG?.trim() || "ffmpeg", ["-hide_banner", "-encoders"], {
    stdio: "inherit", timeout: 10000, killSignal: "SIGKILL",
  });
  process.exitCode = result.error ? 1 : (result.status ?? 1);"#;

static LIBX264: LazyLock<Option<Regex>> =
    LazyLock::new(|| Regex::new(r"(?m)^\s*V\S*[ \t]+libx264(?:[ \t\r]|$)").ok());

pub(super) fn locked<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The array under `key`, empty when absent.
pub(super) fn items<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    let items = value.get(key).and_then(Value::as_array);
    items.map_or(&[], Vec::as_slice)
}

/// Whether two handles are of the same host instance.
pub(super) fn same_host(left: &DeviceHost, right: &DeviceHost) -> bool {
    left.id == right.id && Arc::ptr_eq(&left.summary, &right.summary)
}

pub(super) fn find_device(state: &Value, host_id: &str, device_id: &str) -> Option<Value> {
    let devices = items(state, "devices").iter();
    let mut devices = devices.filter(|device| device["hostId"] == host_id);
    devices.find(|device| device["id"] == device_id).cloned()
}

pub(super) fn host_device(device: &Value) -> HostDevice {
    let field = |key: &str| text(device, key).unwrap_or_default().to_owned();
    HostDevice {
        id: field("id"),
        name: field("name"),
        version: field("version"),
        platform: field("platform"),
        booted: device["booted"] == true,
        physical: device["physical"] == true,
    }
}

/// The agent-device session of a `DeviceSession`.
pub(super) fn session_name(session: &Value) -> String {
    let field = |key: &str| text(session, key).unwrap_or_default();
    agent_device_session(field("threadId"), field("hostId"), field("deviceId"))
}

/// `DeviceHostUnavailableError` for `host`.
pub(super) fn unavailable(host: &DeviceHost, reason: &str) -> DeviceError {
    DeviceError::host_unavailable(&host.id, Some(&host.label), reason, None)
}

/// Sets `key`, or removes it for `undefined`.
fn set_or_remove(state: &mut Value, key: &str, value: Option<Value>) {
    let Some(state) = state.as_object_mut() else {
        return;
    };
    match value {
        Some(value) => state.insert(key.to_owned(), value),
        None => state.remove(key),
    };
}

fn host_ready(ready: DeviceHostAgentReady) -> DeviceHostReady {
    DeviceHostReady {
        node_path: ready.node_path,
        release_agent_session: ready.release_agent_session,
        hub: ready.hub,
        devices: ready.devices,
        run: ready.run,
        helpers: ready.helpers,
        upstream: ready.upstream,
    }
}

/// This machine without any simulator or emulator tools; other hosts say so when they start.
async fn lacks_platforms(host: &DeviceHost) -> Result<bool, DeviceError> {
    let summary = host.summary().await;
    let summary = summary.map_err(|error| device_error("summary", &error))?;
    let mut platforms = items(&summary, "platforms").iter();
    Ok(summary["kind"] == "local" && !platforms.any(|platform| platform["available"] == true))
}

async fn at_once(tasks: impl Iterator<Item: Future<Output = ()>>) {
    let tasks = futures::stream::iter(tasks).buffer_unordered(HOST_CONCURRENCY);
    tasks.collect::<()>().await;
}

/// Takes a device off `bootingDevices` once its boot ends, also when the caller goes away.
struct Booting {
    service: Arc<MakeWithHosts>,
    host_id: String,
    device_id: String,
}

impl Booting {
    fn start(service: &Arc<MakeWithHosts>, device: &Value, thread_id: &Value) -> Self {
        let field = |key: &str| text(device, key).unwrap_or_default().to_owned();
        let booting = Self {
            service: Arc::clone(service),
            host_id: field("hostId"),
            device_id: field("id"),
        };
        let mut entry = device.clone();
        entry["threadId"] = thread_id.clone();
        booting.publish(Some(entry));
        booting
    }

    /// No session retires here, so nothing has to be pruned.
    fn publish(&self, entry: Option<Value>) {
        self.service.commit(|state| {
            let kept = items(state, "bootingDevices").iter().filter(|other| {
                other["hostId"] != self.host_id.as_str() || other["id"] != self.device_id.as_str()
            });
            let booting: Vec<Value> = kept.cloned().chain(entry).collect();
            state["bootingDevices"] = json!(booting);
        });
    }
}

impl Drop for Booting {
    fn drop(&mut self) {
        self.publish(None);
    }
}

impl MakeWithHosts {
    pub(super) fn current_state(&self) -> Value {
        locked(&self.state_ref).state.clone()
    }

    pub(super) fn all_hosts(&self) -> Vec<DeviceHost> {
        locked(&self.hosts).values().cloned().collect()
    }

    pub(super) fn is_current(&self, host: &DeviceHost) -> bool {
        let hosts = locked(&self.hosts);
        let current = hosts.get(&host.id);
        current.is_some_and(|current| same_host(current, host))
    }

    pub(super) fn require_current(&self, host: &DeviceHost) -> Result<(), DeviceError> {
        if self.is_current(host) {
            return Ok(());
        }
        Err(unavailable(host, HOST_CHANGED))
    }

    pub(super) async fn summaries(&self) -> Result<Vec<Value>, DeviceError> {
        let mut summaries = Vec::new();
        for host in self.all_hosts() {
            let summary = host.summary().await;
            summaries.push(summary.map_err(|error| device_error("summary", &error))?);
        }
        Ok(summaries)
    }

    async fn enabled(&self) -> Result<bool, DeviceError> {
        Ok(read_device_settings(&self.get_settings).await?.enabled)
    }

    /// Changes the state and tells subscribers; also says whether a session retired.
    pub(super) fn commit(&self, update: impl FnOnce(&mut Value)) -> (Value, bool) {
        let mut current = locked(&self.state_ref);
        let mut next = current.state.clone();
        update(&mut next);
        next["revision"] = json!(current.state["revision"].as_i64().unwrap_or(0) + 1);
        let kept = items(&next, "sessions");
        let mut previous = items(&current.state, "sessions").iter();
        let retired = previous.any(|session| !kept.contains(session));
        // Sent under the state's lock, so subscribers see the revisions in order.
        locked(&self.state_pub_sub).retain(|subscriber| subscriber.send(next.clone()).is_ok());
        current.state = next.clone();
        (next, retired)
    }

    pub(super) async fn publish(self: &Arc<Self>, update: impl FnOnce(&mut Value)) -> Value {
        let (next, retired) = self.commit(update);
        if retired {
            // In its own task: a committed retirement prunes even if its caller goes away.
            let service = Arc::clone(self);
            let pruned = tokio::spawn(async move { service.prune_launchers().await });
            if let Err(error) = pruned.await {
                tracing::warn!(%error, "could not prune the agent-device launchers");
            }
        }
        next
    }

    /// Binding and pruning read sessions under the lock, so neither acts on a session list the
    /// other has outdated. A retired session's agent-device session ends before its launcher
    /// goes, and a reopen of the same device waits for the lock, so the close cannot end the
    /// reopened session.
    pub(super) async fn prune_launchers(&self) {
        let _permit = self.launcher_lock.lock().await;
        let Some(launchers) = &self.launchers else {
            return;
        };
        let state = self.current_state();
        let live: HashSet<String> = items(&state, "sessions").iter().map(session_name).collect();
        let ending: Vec<String> = {
            let mut bound = locked(&self.bound_launchers);
            let mut host_sessions = locked(&self.host_session_launchers);
            let retired = bound.keys().filter(|session| !live.contains(*session));
            let mut retired: Vec<String> = retired.cloned().collect();
            retired.sort_unstable();
            let launchers = retired.into_iter().filter_map(|session| {
                let launcher = bound.remove(&session)?;
                (!host_sessions.remove(&session)).then_some(launcher)
            });
            launchers.collect()
        };
        let releases = ending
            .iter()
            .filter_map(|launcher| launchers.release(launcher));
        join_all(releases).await;
        launchers.prune(&live).await;
    }

    pub(super) async fn release_launchers(&self, sessions: &[Value]) {
        let _permit = self.launcher_lock.lock().await;
        for session in sessions {
            let name = session_name(session);
            let launcher = locked(&self.bound_launchers).get(&name).cloned();
            let Some(launcher) = launcher else { continue };
            if locked(&self.host_session_launchers).contains(&name) {
                continue;
            }
            let launchers = self.launchers.as_ref();
            let release = launchers.and_then(|launchers| launchers.release(&launcher));
            let Some(release) = release else { continue };
            release.await;
            locked(&self.bound_launchers).remove(&name);
        }
    }

    pub(super) fn resolve_host(&self, host_id: Option<&str>) -> Result<DeviceHost, DeviceError> {
        let id = host_id.unwrap_or(LOCAL_DEVICE_HOST_ID);
        let host = locked(&self.hosts).get(id).cloned();
        host.ok_or_else(|| DeviceError::host_unavailable(id, None, "Unknown host.", None))
    }

    pub(super) async fn set_host_status(
        self: &Arc<Self>,
        host_id: &str,
        status: &str,
        detail: Option<&str>,
    ) -> Value {
        if !locked(&self.hosts).contains_key(host_id) {
            return self.current_state();
        }
        let publish = self.publish(|state| {
            let previous = state["hostStatuses"].get(host_id).cloned();
            let previous = previous.unwrap_or(Value::Null);
            let incomplete = previous.get("incompletePlatforms");
            let android = previous["androidDiscoveryIncomplete"] == true;
            // The phases of a start replaced the cause of an incomplete listing.
            let detail = detail.map(str::to_owned).or_else(|| {
                let restores = status == "ready" && (incomplete.is_some() || android);
                let details = locked(&self.discovery_details);
                details.get(host_id).filter(|_| restores).cloned()
            });
            if host_id == LOCAL_DEVICE_HOST_ID {
                state["hostStatus"] = json!(status);
                set_or_remove(
                    state,
                    "hostStatusDetail",
                    detail.as_ref().map(|text| json!(text)),
                );
            }
            let mut next = json!({ "status": status });
            if android {
                next["androidDiscoveryIncomplete"] = json!(true);
            }
            if let Some(incomplete) = incomplete {
                next["incompletePlatforms"] = incomplete.clone();
            }
            if let Some(detail) = detail {
                next["detail"] = json!(detail);
            }
            state["hostStatuses"][host_id] = next;
        });
        publish.await
    }

    /// `onPhase`: shows the phases of a starting host as its status.
    fn on_phase(self: &Arc<Self>, host_id: &str) -> PhaseCallback {
        let (service, host_id) = (Arc::clone(self), host_id.to_owned());
        Arc::new(move |phase, detail| {
            let (service, host_id) = (Arc::clone(&service), host_id.clone());
            let (phase, detail) = (phase.to_owned(), detail.map(str::to_owned));
            Box::pin(async move {
                let detail = detail.as_deref();
                service.set_host_status(&host_id, &phase, detail).await;
            })
        })
    }

    async fn start_failed(self: &Arc<Self>, host: &DeviceHost, error: BoxError) -> DeviceError {
        let failure = host_failure(host, &error);
        let detail = Some(failure.detail.as_str());
        self.set_host_status(&host.id, "failed", detail).await;
        failure.error
    }

    pub(super) async fn readiness(
        self: &Arc<Self>,
        host_id: Option<&str>,
    ) -> Result<DeviceReadiness, DeviceError> {
        let _permit = self.lifecycle_lock.lock().await;
        let host = self.resolve_host(host_id)?;
        if !self.enabled().await? {
            let reason = "Device support is off. Enable it in the Device panel before installing or starting device tools.";
            return Err(unavailable(&host, reason));
        }
        let ready = match host.ensure_ready(self.on_phase(&host.id)).await {
            Ok(ready) => ready,
            Err(error) => return Err(self.start_failed(&host, error).await),
        };
        self.require_current(&host)?;
        if self.current_state()["hostStatuses"][&host.id]["status"] != "ready" {
            self.set_host_status(&host.id, "ready", None).await;
        }
        let host_id = host.id;
        Ok(DeviceReadiness { host_id, ready })
    }

    pub(super) async fn readiness_if_supported(
        self: &Arc<Self>,
        host_id: Option<&str>,
    ) -> Result<Option<DeviceReadiness>, DeviceError> {
        if !self.enabled().await? {
            return Ok(None);
        }
        let host = self.resolve_host(host_id)?;
        if lacks_platforms(&host).await? {
            return Ok(None);
        }
        self.readiness(Some(&host.id)).await.map(Some)
    }

    pub(super) async fn agent_readiness_if_supported(
        self: &Arc<Self>,
        host_id: Option<&str>,
    ) -> Result<Option<DeviceAgentReadiness>, DeviceError> {
        let _permit = self.lifecycle_lock.lock().await;
        let settings = read_device_settings(&self.get_settings).await?;
        if !settings.enabled || !settings.agent_access_enabled {
            return Ok(None);
        }
        let host = self.resolve_host(host_id)?;
        if lacks_platforms(&host).await? {
            return Ok(None);
        }
        let ready = match host.ensure_agent_ready(self.on_phase(&host.id)).await {
            Ok(ready) => ready,
            Err(error) => return Err(self.start_failed(&host, error).await),
        };
        let summaries = self.summaries().await?;
        self.publish(|state| state["hosts"] = json!(summaries))
            .await;
        self.set_host_status(&host.id, "ready", None).await;
        let agent_device = ready.agent_device.clone();
        let readiness = DeviceReadiness {
            host_id: host.id,
            ready: host_ready(ready),
        };
        Ok(Some(DeviceAgentReadiness {
            readiness,
            agent_device,
        }))
    }

    pub(super) async fn current_readiness(&self, host_id: Option<&str>) -> Option<DeviceReadiness> {
        let host = self.resolve_host(host_id).ok()?;
        let ready = host.current().await?;
        let host_id = host.id;
        Some(DeviceReadiness { host_id, ready })
    }

    pub(super) async fn refresh(
        self: &Arc<Self>,
        ready: &DeviceReadiness,
    ) -> Result<Value, DeviceError> {
        let host_id = ready.host_id.as_str();
        let host = locked(&self.hosts).get(host_id).cloned();
        // A session opened while the listing ran is on a device the listing could not have seen
        // yet; only sessions from before it can be pruned by it.
        let before = items(&self.current_state(), "sessions").to_vec();
        let listed = ready.ready.devices.list().await;
        let listed = listed.map_err(|error| device_error("list", &error))?;
        let mut devices = items(&listed, "devices").to_vec();
        for device in &mut devices {
            device["hostId"] = json!(host_id);
        }
        let detail = text(&listed, "detail").filter(|detail| !detail.is_empty());
        let android_incomplete = listed["androidDiscoveryIncomplete"] == true;
        let incomplete = items(&listed, "incompletePlatforms");
        let summaries = self.summaries().await?;

        let _permit = self.lifecycle_lock.lock().await;
        let is_current = host.is_some_and(|host| self.is_current(&host));
        if !self.enabled().await? || !is_current {
            return Ok(self.current_state());
        }
        {
            let mut details = locked(&self.discovery_details);
            match detail.filter(|_| !incomplete.is_empty() || android_incomplete) {
                Some(detail) => details.insert(host_id.to_owned(), detail.to_owned()),
                None => details.remove(host_id),
            };
        }
        let publish = self.publish(|state| {
            state["hosts"] = json!(summaries);
            if host_id == LOCAL_DEVICE_HOST_ID {
                set_or_remove(
                    state,
                    "hostStatusDetail",
                    detail.map(|detail| json!(detail)),
                );
            }
            let kept = items(state, "devices").iter().filter(|device| {
                device["hostId"] != host_id || incomplete.contains(&device["platform"])
            });
            let new = devices.iter();
            let new = new.filter(|device| !incomplete.contains(&device["platform"]));
            let next: Vec<Value> = kept.chain(new).cloned().collect();
            state["devices"] = json!(next);
            // A host that ends devices itself (Expo stops sessions at their limits) leaves
            // sessions on devices it no longer lists with nothing to stream. Other hosts can miss
            // a device for one listing, so theirs stay.
            if ready.ready.devices.ends_devices {
                let sessions = items(state, "sessions").iter().filter(|session| {
                    let is_listed = |device: &Value| device["id"] == session["deviceId"];
                    session["hostId"] != host_id
                        || !before.contains(session)
                        || devices.iter().any(is_listed)
                });
                let sessions: Vec<Value> = sessions.cloned().collect();
                state["sessions"] = json!(sessions);
            }
            let mut status = json!({ "status": "ready" });
            if let Some(detail) = detail {
                status["detail"] = json!(detail);
            }
            if android_incomplete {
                status["androidDiscoveryIncomplete"] = json!(true);
            }
            if !incomplete.is_empty() {
                status["incompletePlatforms"] = json!(incomplete);
            }
            state["hostStatuses"][host_id] = status;
        });
        Ok(publish.await)
    }

    pub(super) async fn list(self: &Arc<Self>) -> Result<Value, DeviceError> {
        if !self.enabled().await? {
            return Ok(self.current_state());
        }
        let refreshes = self.all_hosts().into_iter().map(|host| {
            let service = Arc::clone(self);
            async move {
                let refreshed = async {
                    let ready = service.readiness_if_supported(Some(&host.id)).await?;
                    if let Some(ready) = ready {
                        service.refresh(&ready).await?;
                    }
                    Ok::<(), DeviceError>(())
                };
                if let Err(error) = refreshed.await {
                    let detail = error.status_detail();
                    let status = service.set_host_status(&host.id, "failed", Some(&detail));
                    status.await;
                }
            }
        });
        at_once(refreshes).await;
        Ok(self.current_state())
    }

    /// Reads each host's tool versions without starting anything.
    pub(super) async fn inspect(self: &Arc<Self>) -> Value {
        let inspections = self.all_hosts().into_iter().map(|host| {
            let service = Arc::clone(self);
            async move {
                let result = match host.inspect().await {
                    Some(result) => result.ok(),
                    None => host.summary().await.ok(),
                };
                if !service.is_current(&host) {
                    return;
                }
                let publish = service.publish(|state| {
                    let hosts = state["hosts"].as_array_mut().into_iter().flatten();
                    for value in hosts.filter(|value| value["id"] == host.id.as_str()) {
                        match &result {
                            Some(summary) => *value = summary.clone(),
                            None => {
                                value["toolInspectionError"] = json!(
                                    "Cannot check versions. Reconnect the host and check again. Installed tools have not been changed."
                                );
                            }
                        }
                    }
                });
                publish.await;
            }
        });
        at_once(inspections).await;
        self.current_state()
    }

    pub(super) async fn retry_host(self: &Arc<Self>, host_id: &str) -> Result<Value, DeviceError> {
        self.resolve_host(Some(host_id))?;
        if !self.enabled().await? {
            return Ok(self.current_state());
        }
        let retried = async {
            let agent = self.agent_readiness_if_supported(Some(host_id)).await?;
            let ready = match agent {
                Some(agent) => Some(agent.readiness),
                None => self.readiness_if_supported(Some(host_id)).await?,
            };
            if let Some(ready) = ready {
                self.refresh(&ready).await?;
            }
            Ok::<(), DeviceError>(())
        };
        if let Err(error) = retried.await {
            let detail = error.status_detail();
            self.set_host_status(host_id, "failed", Some(&detail)).await;
        }
        Ok(self.current_state())
    }

    /// `input` is a `DeviceConfigureInput`.
    pub(super) async fn configure(self: &Arc<Self>, input: &Value) -> Result<Value, DeviceError> {
        let current = read_device_settings(&self.get_settings).await?;
        let given = |key: &str| input.get(key).and_then(Value::as_bool);
        let agent_access = given("agentAccessEnabled");
        let next_enabled = given("enabled").unwrap_or(current.enabled);
        let next_agent_access = agent_access.unwrap_or(current.agent_access_enabled);
        {
            let _permit = self.lifecycle_lock.lock().await;
            let mut patch = Map::new();
            for (setting, key) in [
                ("enableDeviceSupport", "enabled"),
                ("enableAgentDeviceAccess", "agentAccessEnabled"),
                ("deviceOnboardingCompleted", "onboardingCompleted"),
            ] {
                if let Some(value) = given(key) {
                    patch.insert(setting.to_owned(), json!(value));
                }
            }
            let updated = (self.update_settings)(Value::Object(patch)).await;
            let failed = |cause| DeviceError::operation("configure", "settings_failed", cause);
            updated.map_err(failed)?;
            if !next_enabled {
                for host in self.all_hosts() {
                    host.stop().await;
                }
            } else if agent_access == Some(false) {
                for host in self.all_hosts() {
                    host.stop_agent().await;
                }
            }
            let publish = self.publish(|state| {
                state["hostStatus"] = json!(if next_enabled { "idle" } else { "disabled" });
                set_or_remove(state, "hostStatusDetail", None);
                state["hostStatuses"] = json!({});
                if !next_enabled {
                    for key in ["devices", "sessions", "bootingDevices"] {
                        state[key] = json!([]);
                    }
                }
                state["agentAccessEnabled"] = json!(next_agent_access);
                if let Some(completed) = given("onboardingCompleted") {
                    state["onboardingCompleted"] = json!(completed);
                }
            });
            publish.await;
        }
        if next_enabled && agent_access == Some(true) {
            self.agent_readiness_if_supported(None).await?;
        }
        self.list().await
    }

    /// Fails unless the host can show the video of its Android emulators.
    async fn ensure_encoder(&self, ready: &DeviceReadiness) -> Result<(), DeviceError> {
        let encoders = if self.is_without_node && ready.host_id == LOCAL_DEVICE_HOST_ID {
            let ffmpeg = std::env::var("SERVE_EMU_FFMPEG").unwrap_or_default();
            let ffmpeg = Some(js_trim(&ffmpeg)).filter(|path| !path.is_empty());
            let args = ["-hide_banner", "-encoders"].map(str::to_owned).to_vec();
            let limit = json!({ "timeoutMs": 10_000 });
            let ffmpeg = ffmpeg.unwrap_or("ffmpeg");
            ready.ready.run(ffmpeg, args, Some(limit)).await
        } else {
            let args = vec!["-e".to_owned(), LIST_ENCODERS.to_owned()];
            ready.ready.run(&ready.ready.node_path, args, None).await
        };
        let encoders = encoders.map_err(|error| device_error("list encoders", &error))?;
        let missing =
            |reason: &str| DeviceError::platform_unavailable(&ready.host_id, "android", reason);
        if encoders["code"].as_i64() != Some(0) {
            return Err(missing(FFMPEG_MISSING));
        }
        let output = |key: &str| text(&encoders, key).unwrap_or_default();
        let output = format!("{}\n{}", output("stdout"), output("stderr"));
        let encoder = LIBX264.as_ref();
        if !encoder.is_some_and(|encoder| encoder.is_match(&output)) {
            return Err(missing(LIBX264_MISSING));
        }
        Ok(())
    }

    /// `input` is a `DeviceOpenInput`. Returns the `DeviceSession`.
    pub(super) async fn open(
        self: &Arc<Self>,
        input: &Value,
        context: Option<DeviceOpenContext>,
    ) -> Result<Value, DeviceError> {
        let wanted = |key: &str| text(input, key).unwrap_or_default();
        let (device_id, platform) = (wanted("deviceId"), wanted("platform"));
        let host = self.resolve_host(text(input, "hostId"))?;
        let availability = host.platform_availability(platform).await;
        if availability["available"] != true {
            let reason = text(&availability, "reason").unwrap_or("Platform toolchain missing.");
            return Err(DeviceError::platform_unavailable(
                &host.id, platform, reason,
            ));
        }
        let ready = self.readiness(Some(&host.id)).await?;
        let state = self.refresh(&ready).await?;
        let not_found = |device_id: &str| DeviceError::not_found(&host.id, device_id);
        let mut device =
            find_device(&state, &host.id, device_id).ok_or_else(|| not_found(device_id))?;
        // Hosts that route their own streams never encode emulator video with serve-emu's ffmpeg.
        let is_emulator = device["platform"] == "android" && device["physical"] != true;
        if is_emulator && ready.ready.upstream.is_none() {
            self.ensure_encoder(&ready).await?;
        }
        if device["booted"] == true {
            let attached = ready.ready.devices.attach(&host_device(&device)).await;
            attached.map_err(|error| device_error("attach", &error))?;
        } else if input["boot"] != false {
            let booting = Booting::start(self, &device, &input["threadId"]);
            let target = host_device(&device);
            let booted = ready.ready.devices.boot(&target, context).await;
            drop(booting);
            let booted_id = booted.map_err(|error| device_error("boot", &error))?;
            let state = self.refresh(&ready).await?;
            // Retained entries predate the boot, so only a complete listing confirms the booted
            // device.
            let status = &state["hostStatuses"][&host.id];
            let is_listed = !items(status, "incompletePlatforms").contains(&device["platform"]);
            let find = |id: &str| find_device(&state, &host.id, id).filter(|_| is_listed);
            let found = find(&booted_id).or_else(|| find(&target.id));
            device = found.ok_or_else(|| not_found(&booted_id))?;
        }
        self.require_current(&host)?;
        let session = json!({
            "threadId": input["threadId"],
            "hostId": host.id,
            "deviceId": device["id"],
            "platform": device["platform"],
            "openedAt": crate::owned_tables::now_iso(),
        });
        let _permit = self.lifecycle_lock.lock().await;
        if !self.enabled().await? {
            let reason = "Device support was turned off while the device was opening.";
            return Err(unavailable(&host, reason));
        }
        let publish = self.publish(|state| {
            let kept = items(state, "sessions").iter().filter(|existing| {
                let same = |key: &str| existing[key] == session[key];
                !(same("threadId") && same("hostId") && same("deviceId"))
            });
            let sessions: Vec<Value> = kept.cloned().chain([session.clone()]).collect();
            state["sessions"] = json!(sessions);
        });
        publish.await;
        Ok(session)
    }
}
