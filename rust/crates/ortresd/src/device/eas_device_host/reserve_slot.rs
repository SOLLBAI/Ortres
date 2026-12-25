//! Port of `apps/server/src/device/EasDeviceHost.ts` lines 468–942 (part 2 of 2): the session
//! limit, starting and stopping sessions, the device operations and the `DeviceHost` itself.

// The callbacks mirror the TS services one to one.
#![allow(clippy::type_complexity)]

use std::collections::BTreeMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::StreamExt;
use serde_json::{Value, json};
use tokio::sync::{RwLock, watch};
use tokio::task::JoinHandle;

use super::{
    Defect, DeviceBootError, DeviceHostUnavailableError, DevicePlatform, EasDeviceHost,
    LedgerEntry, PLATFORMS, PREVIEW_TIMEOUT, REAP_INTERVAL_MS, RunningSession, STATUS_TTL_MS,
    STOP_CONCURRENCY, TRANSIENT_RETRY_SPACING, TRANSIENT_RETRY_TIMES, UNCERTAIN_CREATE_MS,
    catalog_devices, decode_path_segment, platform_spec, remote_device_id,
};
use crate::device::agent_device_target::{
    AgentDaemonEndpoint as TargetEndpoint, release_agent_device_session,
};
use crate::device::device_host::{
    AgentDaemonEndpoint, AgentDeviceBinding, DeviceHost, DeviceHostAgentReady, DeviceHostReady,
    DeviceHubEndpoint, DeviceOpenContext, DeviceOperations, HostDevice, HubUpstream,
};
use crate::device::device_hub_operations::DeviceOperationError;
use crate::device::eas_project_id::find_eas_project_id;
use crate::device::expo_api::{
    CreateEasSessionInput, ExpoApi, ExpoApiError, HttpClientRequest, HttpClientResponse,
};

type BoxError = Box<dyn std::error::Error + Send + Sync>;
type Action<T> = Pin<Box<dyn Future<Output = T> + Send>>;

const HUB_ORIGIN: &str = "https://api.expo.dev";

/// What `make` takes from its environment besides what part 1 holds.
pub struct EasSessionOptions {
    pub now_ms: Arc<dyn Fn() -> u64 + Send + Sync>,
    /// A random number from 0 to 0xffffff.
    pub random: Arc<dyn Fn() -> u32 + Send + Sync>,
    /// `HostProcess.ExecutablePath`.
    pub node_path: String,
}

/// The second half of the `make` closure: the host's sessions and what runs on them.
pub struct EasSessions {
    host: Arc<EasDeviceHost>,
    options: EasSessionOptions,
    /// Session ids in the order they started, as the TS `Map` lists them.
    order: Mutex<Vec<String>>,
    epoch: watch::Sender<u64>,
    /// Set before the last `stop_all`: a start it does not see must not begin.
    closing: AtomicBool,
    /// Held for reading by every start, so stopping can wait for their cleanup.
    starts: Arc<RwLock<()>>,
    background: Mutex<Vec<JoinHandle<()>>>,
    ready: AtomicBool,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn request_failed(operation: &str, cause: Defect) -> BoxError {
    Box::new(DeviceOperationError {
        operation: operation.to_string(),
        reason: "request_failed".to_string(),
        exit_code: None,
        cause: json!(cause),
    })
}

/// Why `api`, a preview host's answer, names no device, in the words of its schema.
fn names_no_device(platform: DevicePlatform, api: &Value) -> Defect {
    let key = match platform {
        DevicePlatform::Ios => "device",
        DevicePlatform::Android => "serial",
    };
    let problem = match api.as_object().map(|api| api.get(key)) {
        None => return Defect::new("SchemaError", "Expected object"),
        Some(None) => "Missing key",
        Some(Some(Value::String(_))) => "Expected a value with a length of at least 1",
        Some(Some(_)) => "Expected string",
    };
    Defect::new("SchemaError", format!("{problem}\n  at [\"{key}\"]"))
}

/// `encodeURIComponent`.
fn encode_uri_component(value: &str) -> String {
    value
        .bytes()
        .map(|byte| {
            if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
                char::from(byte).to_string()
            } else {
                format!("%{byte:02X}")
            }
        })
        .collect()
}

impl EasSessions {
    pub fn new(host: Arc<EasDeviceHost>, options: EasSessionOptions) -> Arc<Self> {
        Arc::new(Self {
            host,
            options,
            order: Mutex::new(Vec::new()),
            epoch: watch::channel(0).0,
            closing: AtomicBool::new(false),
            starts: Arc::new(RwLock::new(())),
            background: Mutex::new(Vec::new()),
            ready: AtomicBool::new(false),
        })
    }

    fn now(&self) -> u64 {
        (self.options.now_ms)()
    }

    fn unavailable(&self, reason: String) -> DeviceHostUnavailableError {
        self.host.unavailable(reason, None)
    }

    fn stopped_while_starting(&self) -> DeviceHostUnavailableError {
        self.unavailable(format!(
            "{} was stopped while the session started.",
            self.host.config.label
        ))
    }

    /// Waits until the host stops the starts of epoch `started_in`.
    async fn stopped_since(&self, started_in: u64) {
        let mut epoch = self.epoch.subscribe();
        // The sender is `self`'s, so the wait ends only with a new epoch.
        let _ = epoch.wait_for(|epoch| *epoch != started_in).await;
    }

    fn reserve_slot(&self, name: &str) -> Result<(), DeviceHostUnavailableError> {
        let mut state = lock(&self.host.state);
        let pending = state.unresolved.len() + state.uncertain.len();
        let taken = state.sessions.len() + state.starting.len() + pending;
        let max = self.host.config.max_concurrent_sessions;
        if u64::try_from(taken).unwrap_or(u64::MAX) >= max {
            let limit = format!(
                "{} is limited to {max} running {}.",
                self.host.config.label,
                if max == 1 { "session" } else { "sessions" }
            );
            let reason = if pending > 0 {
                let who = if pending == 1 {
                    "A session".to_string()
                } else {
                    format!("{pending} sessions")
                };
                let are = if pending == 1 { "is" } else { "are" };
                format!(
                    "{limit} {who} that failed to start or stop {are} still being cleaned up; try again shortly."
                )
            } else {
                format!("{limit} Close one in the Device panel first.")
            };
            return Err(self.unavailable(reason));
        }
        state.starting.insert(name.to_string());
        Ok(())
    }

    async fn start_session(
        &self,
        device: &HostDevice,
        context: Option<DeviceOpenContext>,
        started_in: u64,
    ) -> Result<String, BoxError> {
        let name = format!(
            "Ortres · {} · {:06x}",
            self.host.config.label,
            (self.options.random)()
        );
        // The credential comes first: without one, the answer is how to sign in, not that the
        // limit is reached.
        // Stopping does not wait for a credential that is slow to come.
        let expo = tokio::select! {
            biased;
            () = self.stopped_since(started_in) => {
                return Err(Box::new(self.stopped_while_starting()));
            }
            expo = self.host.api() => expo?,
        };
        self.reserve_slot(&name)?;
        let result = self
            .create_session(&expo, &name, device, context, started_in)
            .await;
        lock(&self.host.state).starting.remove(&name);
        result
    }

    async fn create_session(
        &self,
        expo: &ExpoApi,
        name: &str,
        device: &HostDevice,
        context: Option<DeviceOpenContext>,
        started_in: u64,
    ) -> Result<String, BoxError> {
        let app_id = self.host.config.app_id.clone().or_else(|| {
            let root = context.and_then(|context| context.workspace_root)?;
            find_eas_project_id(std::path::Path::new(&root))
        });
        let Some(app_id) = app_id.filter(|app_id| !app_id.is_empty()) else {
            return Err(Box::new(self.unavailable(
                "No Expo project to run the session under. Choose one for this host in Settings, or open the device from a thread whose project names extra.eas.projectId in app.json or its app config."
                    .to_string(),
            )));
        };
        let entry = LedgerEntry {
            name: name.to_string(),
            app_id: app_id.clone(),
            recorded_at: self.now() as f64,
            refused: None,
        };
        // Recorded first: a session the ledger cannot hold is never started.
        let recorded = entry.clone();
        self.host
            .write_ledger(move |mut entries| {
                entries.push(recorded);
                entries
            })
            .await?;
        if *self.epoch.borrow() != started_in {
            self.host.forget_entry(name).await;
            return Err(Box::new(self.stopped_while_starting()));
        }
        let platform = if device.platform == "android" {
            DevicePlatform::Android
        } else {
            DevicePlatform::Ios
        };
        let created = expo
            .create(CreateEasSessionInput {
                app_id,
                platform: device.platform.clone(),
                name: name.to_string(),
                max_run_time_minutes: self.host.config.max_session_minutes,
                max_idle_time_minutes: self.host.config.idle_minutes,
            })
            .await;
        let session_id = match created {
            Ok(session_id) => session_id,
            Err(error) => {
                // Unless Expo refused, it may have made the session before failing to answer.
                // Unlisted, it stays counted for a while. Refused, it made nothing: the slot
                // frees, but the record stays for the reaper in case the refusal was misread.
                let (found, _) = self
                    .host
                    .stop_recorded(expo, std::slice::from_ref(&entry))
                    .await;
                if !found.contains(name) {
                    if error.rejected == Some(true) {
                        self.host.mark_refused(name).await;
                    } else {
                        let until = self.now() + UNCERTAIN_CREATE_MS;
                        lock(&self.host.state)
                            .uncertain
                            .insert(name.to_string(), (entry, until));
                    }
                }
                let cause = Some(Defect::from(&error));
                return Err(Box::new(self.host.unavailable(error.message(), cause)));
            }
        };
        let tracked = tokio::select! {
            biased;
            () = self.stopped_since(started_in) => {
                Err(Box::new(self.stopped_while_starting()) as BoxError)
            }
            tracked = self.track_session(expo, &session_id, name, platform, started_in) => tracked,
        };
        if tracked.is_err()
            && self
                .host
                .stop_session(expo, &session_id, name)
                .await
                .is_err()
        {
            // Still running and billed: owned, counted, and retried by listing.
            lock(&self.host.state)
                .unresolved
                .insert(name.to_string(), session_id);
        }
        tracked
    }

    /// Waits for a created session and starts tracking it.
    async fn track_session(
        &self,
        expo: &ExpoApi,
        session_id: &str,
        name: &str,
        platform: DevicePlatform,
        started_in: u64,
    ) -> Result<String, BoxError> {
        let failed = |cause: Defect| DeviceBootError {
            host_id: self.host.config.id.clone(),
            device_id: session_id.to_string(),
            reason: "launch_failed".to_string(),
            cause,
        };
        let endpoints = self.host.await_running(expo, session_id).await?;
        let Some(preview) = endpoints.preview else {
            return Err(Box::new(failed(Defect::new(
                "Error",
                "Expo Simulators returned no preview endpoint",
            ))));
        };
        let origin = reqwest::Url::parse(&preview.url)
            .map_err(|error| failed(Defect::new("TypeError", error.to_string())))?
            .origin()
            .ascii_serialization();
        let remote_device_id = self.preview_device(&origin, &preview.token, platform).await;
        let remote_device_id = remote_device_id.map_err(failed)?;
        if *self.epoch.borrow() != started_in {
            return Err(Box::new(self.stopped_while_starting()));
        }
        lock(&self.order).push(session_id.to_string());
        lock(&self.host.state).sessions.insert(
            session_id.to_string(),
            RunningSession {
                session_id: session_id.to_string(),
                name: name.to_string(),
                platform,
                remote_device_id,
                preview_origin: origin,
                preview_token: preview.token,
                agent: AgentDaemonEndpoint {
                    base_url: endpoints.agent_device.url,
                    token: endpoints.agent_device.token,
                },
                stopping: false,
            },
        );
        Ok(session_id.to_string())
    }

    /// Asks a preview server for a successful answer. Fails as Effect's `HttpClient` does.
    async fn ask_preview(
        &self,
        method: &str,
        url: &str,
        token: &str,
    ) -> Result<HttpClientResponse, Defect> {
        let request = (self.host.http)(HttpClientRequest {
            method: method.to_string(),
            url: url.to_string(),
            headers: BTreeMap::from([("authorization".to_string(), format!("Bearer {token}"))]),
            body: None,
        });
        let answer = tokio::time::timeout(PREVIEW_TIMEOUT, request).await;
        let answer = answer.map_err(|_| {
            let limit = PREVIEW_TIMEOUT.as_secs();
            let message = format!("Operation timed out after '{limit}s'");
            Defect::new("TimeoutError", message)
        })?;
        let answer = answer.map_err(|error| {
            let message = format!("Transport error ({method} {url})");
            Defect::new("HttpClientError", message)
                .caused_by(Defect::new("Error", error.to_string()))
        })?;
        if (200..300).contains(&answer.status) {
            Ok(answer)
        } else {
            let status = answer.status;
            let message = format!("StatusCode: non 2xx status code ({status} {method} {url})");
            Err(Defect::new("HttpClientError", message))
        }
    }

    /// `previewDevice`: the preview host's own id of its device.
    async fn preview_device(
        &self,
        origin: &str,
        token: &str,
        platform: DevicePlatform,
    ) -> Result<String, Defect> {
        let url = format!("{origin}{}/api", platform_spec(platform).preview_prefix);
        let mut attempts = 0;
        loop {
            let answer = self.ask_preview("GET", &url, token).await;
            let device = answer.and_then(|answer| {
                let api: Value = serde_json::from_slice(&answer.body).map_err(|error| {
                    let message = format!("Decode error ({} GET {url})", answer.status);
                    Defect::new("HttpClientError", message)
                        .caused_by(Defect::new("SyntaxError", error.to_string()))
                })?;
                remote_device_id(platform, &api).ok_or_else(|| names_no_device(platform, &api))
            });
            if device.is_ok() || attempts == TRANSIENT_RETRY_TIMES {
                return device;
            }
            attempts += 1;
            tokio::time::sleep(TRANSIENT_RETRY_SPACING).await;
        }
    }

    fn session_for(&self, device_id: &str) -> Option<RunningSession> {
        lock(&self.host.state).sessions.get(device_id).cloned()
    }

    /// The tracked sessions in the order they started.
    fn sessions(&self) -> Vec<RunningSession> {
        let order = lock(&self.order).clone();
        let state = lock(&self.host.state);
        order
            .iter()
            .filter_map(|id| state.sessions.get(id).cloned())
            .collect()
    }

    fn forget(&self, session_id: &str) {
        lock(&self.order).retain(|id| id != session_id);
        let mut state = lock(&self.host.state);
        state.sessions.remove(session_id);
        state.checked_at.remove(session_id);
    }

    /// Expo ends sessions on its own at their run or idle limit; stop listing those. A stop that
    /// failed earlier is retried, and recorded sessions nothing tracks are reaped now and then.
    async fn drop_ended(&self) {
        let now = self.now();
        let sessions = self.sessions();
        let (stale, unresolved, reap) = {
            let mut state = lock(&self.host.state);
            if state.closed {
                return;
            }
            let stale: Vec<RunningSession> = sessions
                .into_iter()
                .filter(|session| {
                    let checked = state.checked_at.get(&session.session_id).copied();
                    session.stopping || now.saturating_sub(checked.unwrap_or(0)) > STATUS_TTL_MS
                })
                .collect();
            let reap_due = now.saturating_sub(state.reaped_at) > REAP_INTERVAL_MS;
            if stale.is_empty()
                && state.unresolved.is_empty()
                && state.uncertain.is_empty()
                && !reap_due
            {
                return;
            }
            let reap = reap_due || !state.uncertain.is_empty();
            if reap {
                state.reaped_at = now;
            }
            let unresolved: Vec<(String, String)> = state
                .unresolved
                .iter()
                .map(|(name, id)| (name.clone(), id.clone()))
                .collect();
            (stale, unresolved, reap)
        };
        let Ok(expo) = self.host.api_for_stop().await else {
            // Without a credential no sweep can look; a record Expo would have listed by now
            // still stops counting, so the limit is not held forever.
            lock(&self.host.state)
                .uncertain
                .retain(|_, (_, until)| now < *until);
            return;
        };
        self.retry_all(&expo, &unresolved).await;
        let refreshes: Vec<_> = stale
            .iter()
            .map(|session| self.refresh_session(&expo, session, now))
            .collect();
        futures::stream::iter(refreshes)
            .buffer_unordered(STOP_CONCURRENCY)
            .collect::<Vec<()>>()
            .await;
        if reap {
            self.host.reap_leftovers(&expo, self.now()).await;
        }
    }

    async fn retry_all<'a>(
        &self,
        expo: &ExpoApi,
        unresolved: impl IntoIterator<Item = &'a (String, String)>,
    ) {
        let retries: Vec<_> = unresolved
            .into_iter()
            .map(|(name, session_id)| self.host.retry_unresolved(expo, name, session_id))
            .collect();
        futures::stream::iter(retries)
            .buffer_unordered(STOP_CONCURRENCY)
            .collect::<Vec<()>>()
            .await;
    }

    /// Retries a stopping session, or drops one that Expo has ended.
    async fn refresh_session(&self, expo: &ExpoApi, session: &RunningSession, now: u64) {
        let id = &session.session_id;
        if session.stopping {
            if self
                .host
                .stop_session(expo, id, &session.name)
                .await
                .is_ok()
            {
                self.forget(id);
                return;
            }
            // A session Expo already ended is let go even if stopping it keeps failing.
            if let Ok(current) = expo.session(id).await
                && (current.status == "STOPPED" || current.status == "ERRORED")
            {
                self.forget(id);
                self.host.forget_entry(&session.name).await;
            }
        } else if let Ok(current) = expo.session(id).await {
            if current.status == "STOPPED" || current.status == "ERRORED" {
                self.forget(id);
                self.host.forget_entry(&session.name).await;
            } else {
                lock(&self.host.state).checked_at.insert(id.clone(), now);
            }
        }
    }

    /// Stops a tracked session. Until Expo confirms, it stays tracked: listed, counted against
    /// the limit, and retried by the next listing.
    async fn stop_tracked(
        &self,
        expo: &ExpoApi,
        session: &RunningSession,
    ) -> Result<(), ExpoApiError> {
        if let Some(tracked) = lock(&self.host.state).sessions.get_mut(&session.session_id) {
            tracked.stopping = true;
        }
        self.host
            .stop_session(expo, &session.session_id, &session.name)
            .await?;
        self.forget(&session.session_id);
        Ok(())
    }

    async fn list(&self) -> Value {
        self.drop_ended().await;
        let catalog = catalog_devices();
        let running = self.sessions().into_iter().map(|session| HostDevice {
            id: session.session_id,
            platform: session.platform.as_str().to_string(),
            name: platform_spec(session.platform).name.to_string(),
            version: "Cloud".to_string(),
            booted: true,
            physical: false,
        });
        let devices: Vec<Value> = catalog
            .into_iter()
            .chain(running)
            .map(|device| {
                json!({
                    "id": device.id,
                    "platform": device.platform,
                    "name": device.name,
                    "version": device.version,
                    "booted": device.booted,
                    "physical": device.physical,
                })
            })
            .collect();
        json!({ "devices": devices })
    }

    async fn boot(
        self: Arc<Self>,
        device: HostDevice,
        context: Option<DeviceOpenContext>,
    ) -> Result<String, BoxError> {
        if self.session_for(&device.id).is_some() {
            return Ok(device.id);
        }
        // Read before anything yields, so a stop that lands while the start reads settings or
        // files is seen.
        let started_in = *self.epoch.borrow();
        let guard = Arc::clone(&self.starts).read_owned().await;
        // `close` has waited for the starts it stops, and nothing would stop this one.
        if self.closing.load(Ordering::SeqCst) {
            return Err(Box::new(self.stopped_while_starting()));
        }
        // A task of its own: a caller that goes away does not abandon a billed session.
        let start = tokio::spawn(async move {
            let _guard = guard;
            self.start_session(&device, context, started_in).await
        });
        start.await?
    }

    async fn shutdown(&self, device: Value) -> Result<(), BoxError> {
        let id = device.get("id").and_then(Value::as_str).unwrap_or("");
        let Some(session) = self.session_for(id) else {
            return Ok(());
        };
        let stopped = match self.host.api_for_stop().await {
            Ok(expo) => {
                let stopped = self.stop_tracked(&expo, &session).await;
                stopped.map_err(|error| Defect::from(&error))
            }
            Err(error) => Err(Defect::from(error)),
        };
        stopped.map_err(|cause| request_failed("shutdown", cause))
    }

    async fn screenshot(&self, device: HostDevice) -> Result<Vec<u8>, BoxError> {
        let Some(session) = self.session_for(&device.id) else {
            return Err(request_failed(
                "screenshot",
                Defect::new("Error", "The Expo Simulator is not running"),
            ));
        };
        let url = format!(
            "{}{}/api/screenshot?device={}",
            session.preview_origin,
            platform_spec(session.platform).preview_prefix,
            encode_uri_component(&session.remote_device_id)
        );
        let answer = self.ask_preview("POST", &url, &session.preview_token);
        let answer = answer.await;
        answer
            .map(|answer| answer.body)
            .map_err(|cause| request_failed("screenshot", cause))
    }

    fn agent_endpoint(&self, device_id: &str) -> Result<AgentDeviceBinding, BoxError> {
        let Some(session) = self.session_for(device_id) else {
            return Err(Box::new(self.unavailable(
                "This Expo Simulator is no longer running.".to_string(),
            )));
        };
        Ok(AgentDeviceBinding {
            base_url: session.agent.base_url,
            token: session.agent.token,
            agent_device_id: Some(session.remote_device_id),
            session: None,
            state_dir: None,
            install_directory: None,
        })
    }

    /// Clients name the device by its session id; the preview host knows it by its own id, so
    /// the session id is swapped for that in the path and in the `device` parameter. A session
    /// answers only on its own platform's server.
    fn upstream(&self, hub_path: &str, search: &[(String, String)]) -> Option<HubUpstream> {
        let platform = PLATFORMS.into_iter().find(|platform| {
            hub_path
                .strip_prefix(platform_spec(*platform).hub_prefix)
                .is_some_and(|rest| rest.starts_with('/'))
        })?;
        // The segment after `helper/`, and the path from the slash that ends it.
        let helper = hub_path
            .strip_prefix("/vendor/serve-sim/helper/")
            .and_then(|rest| rest.find('/').map(|at| rest.split_at(at)))
            .filter(|(segment, _)| !segment.is_empty());
        let device_id = match helper {
            Some((segment, _)) => Some(decode_path_segment(segment)?),
            None => {
                let device = search.iter().find(|(name, _)| name == "device");
                device.map(|(_, id)| id.clone())
            }
        };
        let session = match device_id {
            Some(device_id) => self.session_for(&device_id),
            None => {
                let mut sessions = self.sessions();
                if sessions.len() == 1 {
                    sessions.pop()
                } else {
                    None
                }
            }
        }
        .filter(|session| session.platform == platform)?;
        let spec = platform_spec(platform);
        let path = match helper {
            Some((_, rest)) => format!(
                "/helper/{}{rest}",
                encode_uri_component(&session.remote_device_id)
            ),
            None => format!(
                "{}{}",
                spec.preview_prefix,
                &hub_path[spec.hub_prefix.len()..]
            ),
        };
        // As `URLSearchParams.set`: the first `device` takes the value, the others go.
        let mut is_set = false;
        let params: Vec<(&String, &String)> = search
            .iter()
            .filter_map(|(name, value)| match name.as_str() {
                "device" if std::mem::replace(&mut is_set, true) => None,
                "device" => Some((name, &session.remote_device_id)),
                _ => Some((name, value)),
            })
            .collect();
        let mut url = reqwest::Url::parse(&session.preview_origin).ok()?;
        let query = if params.is_empty() {
            String::new()
        } else {
            url.query_pairs_mut().extend_pairs(params);
            format!("?{}", url.query().unwrap_or(""))
        };
        let token = &session.preview_token;
        Some(HubUpstream {
            url: format!("{}{path}{query}", session.preview_origin),
            headers: BTreeMap::from([("authorization".to_string(), format!("Bearer {token}"))]),
            protocols: vec![format!("{}.token.{token}", spec.protocol)],
        })
    }

    fn device_operations(self: &Arc<Self>) -> DeviceOperations {
        let list = Arc::clone(self);
        let boot = Arc::clone(self);
        let shutdown = Arc::clone(self);
        let screenshot = Arc::clone(self);
        let agent = Arc::clone(self);
        DeviceOperations {
            list: Arc::new(move || {
                let this = Arc::clone(&list);
                Box::pin(async move { Ok(this.list().await) })
            }),
            boot: Arc::new(move |device, context| {
                Box::pin(Arc::clone(&boot).boot(device, context))
            }),
            attach: Arc::new(|_| Box::pin(async { Ok(()) })),
            shutdown: Arc::new(move |device| {
                let this = Arc::clone(&shutdown);
                Box::pin(async move { this.shutdown(device).await })
            }),
            screenshot: Arc::new(move |device| {
                let this = Arc::clone(&screenshot);
                Box::pin(async move { this.screenshot(device).await })
            }),
            agent_endpoint: Some(Arc::new(move |device_id: String| {
                let this = Arc::clone(&agent);
                Box::pin(async move { this.agent_endpoint(&device_id) })
            })),
            ends_devices: true,
        }
    }

    fn ready_host(self: &Arc<Self>) -> DeviceHostReady {
        let release = Arc::clone(self);
        let upstream = Arc::clone(self);
        DeviceHostReady {
            node_path: self.options.node_path.clone(),
            hub: DeviceHubEndpoint {
                origin: HUB_ORIGIN.to_string(),
                token: None,
            },
            devices: self.device_operations(),
            upstream: Some(Arc::new(move |hub_path: String, search| {
                let this = Arc::clone(&upstream);
                Box::pin(async move { Ok(this.upstream(&hub_path, &search)) })
            })),
            // Each session runs its own daemon, so one that has ended holds no agent sessions.
            release_agent_session: Some(Arc::new(move |session: String, device_id: String| {
                let this = Arc::clone(&release);
                Box::pin(async move {
                    if let Some(running) = this.session_for(&device_id) {
                        let endpoint = TargetEndpoint {
                            base_url: running.agent.base_url,
                            token: running.agent.token,
                            state_dir: None,
                        };
                        release_agent_device_session(&endpoint, &session).await?;
                    }
                    Ok(())
                })
            })),
            // Device settings run simctl on the simulator's own machine, which Expo does not
            // expose.
            run: Arc::new(|_, _, _| {
                Box::pin(async {
                    Ok(json!({
                        "stdout": "",
                        "stderr": "Devices from Expo Simulators cannot run host commands.",
                        "code": 127,
                    }))
                })
            }),
            helpers: json!({ "serveSimAxSettings": null, "serveSimCli": null }),
        }
    }

    pub async fn ensure_ready(self: &Arc<Self>) -> DeviceHostReady {
        if !self.ready.load(Ordering::SeqCst) {
            self.host.adopt_recorded(self.now());
            // Without a credential the host is still ready: opening a device then says how to
            // sign in, and listing reaps once one is there.
            let this = Arc::clone(self);
            let reap = tokio::spawn(async move {
                if let Ok(expo) = this.host.api().await {
                    this.host.reap_leftovers(&expo, this.now()).await;
                }
            });
            lock(&self.background).push(reap);
            self.ready.store(true, Ordering::SeqCst);
        }
        self.ready_host()
    }

    /// A session whose stop fails stays tracked for the next listing to retry, and stays in the
    /// ledger for the next server if this one closes first.
    pub async fn stop_all(&self) {
        lock(&self.host.state).epoch += 1;
        self.epoch.send_modify(|epoch| *epoch += 1);
        // Interrupted starts stop the sessions they created before this returns.
        drop(self.starts.write().await);
        let background = std::mem::take(&mut *lock(&self.background));
        for task in background {
            task.abort();
            // An aborted task only reports that it was aborted.
            let _ = task.await;
        }
        let Ok(expo) = self.host.api_for_stop().await else {
            return;
        };
        let sessions = self.sessions();
        let stops: Vec<_> = sessions
            .iter()
            .map(|session| self.stop_tracked(&expo, session))
            .collect();
        // A failed stop is logged by `stop_session` and stays tracked.
        futures::stream::iter(stops)
            .buffer_unordered(STOP_CONCURRENCY)
            .collect::<Vec<_>>()
            .await;
        let unresolved: Vec<(String, String)> = lock(&self.host.state)
            .unresolved
            .iter()
            .map(|(name, id)| (name.clone(), id.clone()))
            .collect();
        self.retry_all(&expo, &unresolved).await;
        // Also stop a recorded session a create with an unknown outcome made after all.
        self.host.reap_leftovers(&expo, self.now()).await;
    }

    /// The scope's finalizer.
    pub async fn close(&self) {
        self.closing.store(true, Ordering::SeqCst);
        self.stop_all().await;
        // Under the ledger lock, so a write still in flight lands before a replacement writes
        // its own, which that write would overwrite.
        let _permit = self.host.ledger_lock.lock().await;
        lock(&self.host.state).closed = true;
    }

    /// Each server signs in on its own, so one with no Expo credential answers for itself.
    /// Reading the credential is local; whether Expo accepts it is only known once a session
    /// starts.
    async fn platform_availability(&self, platform: &str) -> Value {
        match (self.host.resolve_credential)().await {
            Ok(_) => json!({ "platform": platform, "available": true }),
            Err(error) => {
                json!({ "platform": platform, "available": false, "reason": error.message })
            }
        }
    }

    async fn summary(&self) -> Value {
        json!({
            "id": self.host.config.id,
            "label": self.host.config.label,
            "kind": "eas",
            "platforms": [
                self.platform_availability("ios").await,
                self.platform_availability("android").await,
            ],
            // Nothing to install: the hub and agent-device daemon run in each session.
            "hubInstalled": true,
            "agentDeviceInstalled": true,
        })
    }

    pub fn device_host(self: &Arc<Self>) -> DeviceHost {
        let summary = Arc::clone(self);
        let availability = Arc::clone(self);
        let ready = Arc::clone(self);
        let agent_ready = Arc::clone(self);
        let current = Arc::clone(self);
        let stop = Arc::clone(self);
        DeviceHost {
            id: self.host.config.id.clone(),
            label: self.host.config.label.clone(),
            summary: Arc::new(move || {
                let this = Arc::clone(&summary);
                Box::pin(async move { Ok(this.summary().await) })
            }),
            inspect: None,
            platform_availability: Arc::new(move |platform: String| {
                let this = Arc::clone(&availability);
                Box::pin(async move { this.platform_availability(&platform).await })
            }),
            ensure_ready: Arc::new(move |_| {
                let this = Arc::clone(&ready);
                Box::pin(async move { Ok(this.ensure_ready().await) })
            }),
            ensure_agent_ready: Arc::new(move |_| {
                let this = Arc::clone(&agent_ready);
                Box::pin(async move {
                    let ready = this.ensure_ready().await;
                    Ok(DeviceHostAgentReady {
                        node_path: ready.node_path,
                        release_agent_session: ready.release_agent_session,
                        hub: ready.hub,
                        devices: ready.devices,
                        run: ready.run,
                        helpers: ready.helpers,
                        upstream: ready.upstream,
                        agent_device: None,
                    })
                })
            }),
            current: Arc::new(move || {
                let this = Arc::clone(&current);
                Box::pin(
                    async move { this.ready.load(Ordering::SeqCst).then(|| this.ready_host()) },
                )
            }),
            stop_agent: Arc::new(|| Box::pin(async {})),
            // Unlike machines the user owns, every running session here is billed.
            stop: Arc::new(move || {
                let this = Arc::clone(&stop);
                Box::pin(async move { this.stop_all().await })
            }),
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::device::device_service::DeviceService as _;
    use crate::device::device_service::test_hosts::{Logged, in_time, serve_agent, service_on};
    use crate::device::eas_device_host::{
        EasDeviceHostConfig, HttpClientFn, ResolveCredential, resolve_saved_expo_credential,
    };
    use crate::device::expo_api::resolve_expo_credential;
    use crate::server_secret_resolver::{self, SecretProviderDriver, SecretProviderSettings};
    use crate::settings_secret_value::{SecretReference, SettingsSecretValue};
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicU64, AtomicUsize};
    use tokio::sync::Notify;

    const APP_ID: &str = "d763fcb8-d37c-41ea-a773-b54a0ab4a454";

    #[derive(Default)]
    struct Gate {
        requested: Notify,
        release: Notify,
    }

    impl Gate {
        async fn pass(&self) {
            self.requested.notify_one();
            self.release.notified().await;
        }
    }

    /// Expo's API and one session's preview host, recording what was asked of them.
    #[derive(Default)]
    struct FakeExpo {
        calls: Mutex<Vec<(String, Value)>>,
        previews: Mutex<Vec<String>>,
        status: Mutex<Option<&'static str>>,
        reject_create: bool,
        omit_created_from_active: bool,
        fail_stop: AtomicBool,
        fail_list: bool,
        preview_gate: Option<Gate>,
        /// What the preview host answers instead of its device.
        preview_answer: Option<(u16, &'static str)>,
        stop_gate: Option<Gate>,
        session_gate: Option<Gate>,
        session_gate_armed: AtomicBool,
        /// Where its sessions' agent daemons answer.
        agent_url: Option<String>,
        created: AtomicUsize,
        created_name: Mutex<String>,
    }

    impl FakeExpo {
        fn named(&self, operation: &str) -> Vec<Value> {
            lock(&self.calls)
                .iter()
                .filter(|(name, _)| name == operation)
                .map(|(_, variables)| variables.clone())
                .collect()
        }

        fn stopped(&self) -> Vec<String> {
            self.named("T3StopEasSimulatorSession")
                .iter()
                .map(|variables| variables["id"].as_str().unwrap().to_string())
                .collect()
        }

        async fn respond(&self, request: HttpClientRequest) -> HttpClientResponse {
            let authorization = &request.headers["authorization"];
            let Some(path) = request.url.strip_prefix("https://preview.test") else {
                assert_eq!(authorization, "Bearer expo-token");
                return self.answer(request.body.unwrap()).await;
            };
            assert_eq!(authorization, "Bearer preview-token");
            lock(&self.previews).push(format!("{} {path}", request.method));
            if let Some(gate) = &self.preview_gate {
                gate.pass().await;
            }
            if let Some((status, body)) = self.preview_answer {
                let body = body.as_bytes().to_vec();
                return HttpClientResponse { status, body };
            }
            let body = if path.contains("/api/screenshot") {
                vec![137, 80, 78, 71]
            } else if path == "/vendor/serve-emu/api" {
                json!({ "serial": "emulator-5554" })
                    .to_string()
                    .into_bytes()
            } else {
                json!({ "device": "UDID-1" }).to_string().into_bytes()
            };
            HttpClientResponse { status: 200, body }
        }

        async fn answer(&self, body: Value) -> HttpClientResponse {
            let respond = |status: u16, value: Value| HttpClientResponse {
                status,
                body: value.to_string().into_bytes(),
            };
            let bad_gateway = || HttpClientResponse {
                status: 502,
                body: b"bad gateway".to_vec(),
            };
            let query = body["query"].as_str().unwrap();
            let operation = query.split([' ', '(']).nth(1).unwrap().to_string();
            let variables = body["variables"].clone();
            lock(&self.calls).push((operation.clone(), variables.clone()));
            match operation.as_str() {
                "T3CreateEasSimulatorSession" => {
                    *lock(&self.created_name) =
                        variables["input"]["name"].as_str().unwrap().to_string();
                    if self.reject_create {
                        return respond(
                            200,
                            json!({
                                "errors": [{
                                    "message": "Device run sessions are not enabled for this account.",
                                    "extensions": { "errorType": "USER" },
                                }],
                                "data": null,
                            }),
                        );
                    }
                    let created = self.created.fetch_add(1, Ordering::SeqCst) + 1;
                    respond(
                        200,
                        json!({ "data": { "deviceRunSession": {
                            "createDeviceRunSession": { "id": format!("session-{created}") },
                        } } }),
                    )
                }
                "T3ActiveEasSimulatorSessions" => {
                    if self.fail_list {
                        return bad_gateway();
                    }
                    let mut edges = Vec::new();
                    if !self.omit_created_from_active {
                        let name = lock(&self.created_name).clone();
                        edges.push(
                            json!({ "node": { "id": "orphan", "status": "NEW", "name": name } }),
                        );
                    }
                    edges.push(json!({ "node": {
                        "id": "someone-else",
                        "status": "IN_PROGRESS",
                        "name": "Ortres · Expo Simulators · 000000",
                    } }));
                    respond(
                        200,
                        json!({ "data": { "app": { "byId": {
                            "deviceRunSessionsPaginated": { "edges": edges },
                        } } } }),
                    )
                }
                "T3EasSimulatorSession" => {
                    if self.session_gate_armed.swap(false, Ordering::SeqCst)
                        && let Some(gate) = &self.session_gate
                    {
                        gate.pass().await;
                    }
                    let status = lock(&self.status).unwrap_or("IN_PROGRESS");
                    let agent_url = self.agent_url.as_deref().unwrap_or("https://agent.test");
                    respond(
                        200,
                        json!({ "data": { "deviceRunSessions": { "byId": {
                            "id": variables["id"],
                            "status": status,
                            "remoteConfig": {
                                "__typename": "AgentDeviceRunSessionRemoteConfig",
                                "agentDeviceRemoteSessionUrl": agent_url,
                                "agentDeviceRemoteSessionToken": "agent-token",
                                "webPreviewToken": "preview-token",
                                "previewApiUrl": "https://preview.test?token=preview-token",
                            },
                        } } } }),
                    )
                }
                _ => {
                    if let Some(gate) = &self.stop_gate {
                        gate.pass().await;
                    }
                    if self.fail_stop.load(Ordering::SeqCst) {
                        return bad_gateway();
                    }
                    respond(
                        200,
                        json!({ "data": { "deviceRunSession": {
                            "ensureDeviceRunSessionStopped": {
                                "id": variables["id"],
                                "status": "STOPPED",
                            },
                        } } }),
                    )
                }
            }
        }
    }

    struct Setup {
        app_id: Option<&'static str>,
        max_concurrent_sessions: u64,
        /// Used instead of `token`.
        credential: Option<ResolveCredential>,
        /// The token the credential holds, or why it cannot be read.
        token: Arc<Mutex<Result<String, String>>>,
        clock: Arc<AtomicU64>,
    }

    impl Default for Setup {
        fn default() -> Self {
            Self {
                app_id: Some(APP_ID),
                max_concurrent_sessions: 2,
                credential: None,
                token: Arc::new(Mutex::new(Ok("expo-token".to_string()))),
                clock: Arc::new(AtomicU64::new(1_000_000_000)),
            }
        }
    }

    fn make_host(expo: &Arc<FakeExpo>, state_dir: &str, setup: &Setup) -> Arc<EasSessions> {
        let fake = Arc::clone(expo);
        let http: HttpClientFn = Arc::new(move |request| {
            let fake = Arc::clone(&fake);
            Box::pin(async move { Ok(fake.respond(request).await) })
        });
        let config = EasDeviceHostConfig {
            id: "eas".to_string(),
            label: "Expo Simulators".to_string(),
            app_id: setup.app_id.map(str::to_string),
            max_session_minutes: 25,
            idle_minutes: 5,
            max_concurrent_sessions: setup.max_concurrent_sessions,
        };
        let token = Arc::clone(&setup.token);
        let home = state_dir.to_string();
        let from_token: ResolveCredential = Arc::new(move || {
            let credential = lock(&token).clone().and_then(|token| {
                let credential = resolve_expo_credential(&token, &HashMap::new(), &home);
                credential.map_err(|error| error.to_string())
            });
            let credential = credential.map_err(|message| Defect::new("Error", message));
            Box::pin(async move { credential })
        });
        let credential = setup.credential.clone().unwrap_or(from_token);
        let host = EasDeviceHost::make(config, state_dir.to_string(), http, credential);
        let clock = Arc::clone(&setup.clock);
        let random = AtomicUsize::new(0);
        EasSessions::new(
            Arc::new(host),
            EasSessionOptions {
                now_ms: Arc::new(move || clock.load(Ordering::SeqCst)),
                random: Arc::new(move || random.fetch_add(1, Ordering::SeqCst) as u32 + 1),
                node_path: "node".to_string(),
            },
        )
    }

    fn state_dir() -> (tempfile::TempDir, String) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().to_string_lossy().into_owned();
        (dir, path)
    }

    async fn catalog_device(ready: &DeviceHostReady, index: usize) -> HostDevice {
        let listed = ready.devices.list().await.unwrap();
        let device = &listed["devices"][index];
        HostDevice {
            id: device["id"].as_str().unwrap().to_string(),
            platform: device["platform"].as_str().unwrap().to_string(),
            name: device["name"].as_str().unwrap().to_string(),
            version: device["version"].as_str().unwrap().to_string(),
            booted: false,
            physical: false,
        }
    }

    async fn ids(ready: &DeviceHostReady) -> Vec<String> {
        ready.devices.list().await.unwrap()["devices"]
            .as_array()
            .unwrap()
            .iter()
            .map(|device| device["id"].as_str().unwrap().to_string())
            .collect()
    }

    async fn boot(ready: &DeviceHostReady, device: &HostDevice) -> Result<String, String> {
        ready
            .devices
            .boot(device, None)
            .await
            .map_err(|error| error.to_string())
    }

    async fn upstream(ready: &DeviceHostReady, path: &str, query: &str) -> Option<HubUpstream> {
        let search = query
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect();
        ready.upstream(path, search).await.unwrap().unwrap()
    }

    #[tokio::test]
    async fn starts_a_bounded_session_and_routes_its_stream_and_agent() {
        let (_dir, path) = state_dir();
        let expo = Arc::new(FakeExpo::default());
        let host = make_host(&expo, &path, &Setup::default());
        let ready = host.ensure_ready().await;
        assert_eq!(ids(&ready).await, ["eas-ios", "eas-android"]);

        let ios = catalog_device(&ready, 0).await;
        assert_eq!(boot(&ready, &ios).await.unwrap(), "session-1");
        let input = expo.named("T3CreateEasSimulatorSession")[0]["input"].clone();
        assert_eq!(input["appId"], APP_ID);
        assert_eq!(input["platform"], "IOS");
        assert_eq!(input["type"], "AGENT_DEVICE");
        assert_eq!(input["maxRunTimeMinutes"], 25);
        assert_eq!(input["maxIdleTimeMinutes"], 5);
        let listed = ready.devices.list().await.unwrap();
        assert_eq!(listed["devices"][2]["id"], "session-1");
        assert_eq!(listed["devices"][2]["booted"], true);
        let binding = ready
            .devices
            .agent_endpoint("session-1")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(binding.base_url, "https://agent.test");
        assert_eq!(binding.token, "agent-token");
        assert_eq!(binding.agent_device_id.as_deref(), Some("UDID-1"));

        let routed = upstream(
            &ready,
            "/vendor/serve-sim/helper/session-1/webrtc/offer",
            "hostId=eas",
        )
        .await
        .unwrap();
        assert_eq!(
            routed.url,
            "https://preview.test/helper/UDID-1/webrtc/offer?hostId=eas"
        );
        assert_eq!(routed.headers["authorization"], "Bearer preview-token");
        assert_eq!(routed.protocols, ["serve-sim.token.preview-token"]);
        let socket = upstream(&ready, "/vendor/serve-sim/helper/ws", "device=session-1")
            .await
            .unwrap();
        assert_eq!(socket.url, "https://preview.test/helper/ws?device=UDID-1");
        assert_eq!(upstream(&ready, "/vendor/serve-emu/ws", "").await, None);
        assert_eq!(
            upstream(&ready, "/vendor/serve-sim/helper/%E0/config", "").await,
            None
        );

        host.close().await;
        assert_eq!(expo.stopped(), ["session-1"]);
    }

    /// A secret provider that holds `value` under "expo#token".
    struct Homelab(Option<&'static str>);

    impl SecretProviderDriver for Homelab {
        fn kind(&self) -> &str {
            "homelab"
        }

        fn decode_config(&self, config: &Value) -> Option<Value> {
            Some(config.clone())
        }

        fn is_reference(&self, reference: &str) -> bool {
            reference == "expo#token"
        }

        fn read<'a>(
            &'a self,
            _config: &'a Value,
            references: &'a [String],
        ) -> Pin<Box<dyn Future<Output = Vec<Option<String>>> + Send + 'a>> {
            let value = self.0.map(str::to_string);
            Box::pin(async move { vec![value; references.len()] })
        }
    }

    fn named_secret(value: Option<&'static str>, home: &str) -> ResolveCredential {
        let driver: Arc<dyn SecretProviderDriver> = Arc::new(Homelab(value));
        let secrets = server_secret_resolver::make(vec![driver], || {
            let provider = SecretProviderSettings {
                kind: "homelab".to_string(),
                label: "Homelab".to_string(),
                config: Value::Null,
            };
            HashMap::from([("homelab".to_string(), provider)])
        });
        let saved = SettingsSecretValue::Reference(SecretReference {
            provider: "homelab".to_string(),
            reference: "expo#token".to_string(),
        });
        // Another login on this machine, which a named secret must never fall back to.
        let environment = HashMap::from([("EXPO_TOKEN".to_string(), "expo-token".to_string())]);
        resolve_saved_expo_credential(Arc::new(secrets), saved, environment, home.to_string())
    }

    #[tokio::test]
    async fn reads_its_token_from_the_secret_the_setting_names() {
        let (_dir, path) = state_dir();
        let expo = Arc::new(FakeExpo::default());
        let setup = Setup {
            credential: Some(named_secret(Some("expo-token"), &path)),
            ..Setup::default()
        };
        let host = make_host(&expo, &path, &setup);
        let ready = host.ensure_ready().await;
        let device = catalog_device(&ready, 0).await;
        assert_eq!(boot(&ready, &device).await.unwrap(), "session-1");
    }

    #[tokio::test]
    async fn fails_when_its_secret_cannot_be_read() {
        let (_dir, path) = state_dir();
        let expo = Arc::new(FakeExpo::default());
        let setup = Setup {
            credential: Some(named_secret(None, &path)),
            ..Setup::default()
        };
        let host = make_host(&expo, &path, &setup);
        let ready = host.ensure_ready().await;
        let device = catalog_device(&ready, 0).await;
        let failure = boot(&ready, &device).await.unwrap_err();
        assert!(failure.contains("secret provider \"Homelab\""), "{failure}");
        assert!(expo.named("T3CreateEasSimulatorSession").is_empty());
    }

    #[tokio::test]
    async fn still_stops_its_sessions_when_the_secret_becomes_unreadable() {
        let (_dir, path) = state_dir();
        let expo = Arc::new(FakeExpo::default());
        let setup = Setup::default();
        let host = make_host(&expo, &path, &setup);
        let ready = host.ensure_ready().await;
        let device = catalog_device(&ready, 0).await;
        assert_eq!(boot(&ready, &device).await.unwrap(), "session-1");

        *lock(&setup.token) = Err("unreadable".to_string());
        ready
            .devices
            .shutdown(json!({ "id": "session-1" }))
            .await
            .unwrap();
        assert_eq!(expo.stopped(), ["session-1"]);
        host.close().await;
    }

    #[tokio::test]
    async fn runs_an_android_session_through_serve_emu_beside_an_ios_one() {
        let (_dir, path) = state_dir();
        let expo = Arc::new(FakeExpo::default());
        let host = make_host(&expo, &path, &Setup::default());
        assert_eq!(
            host.device_host().platform_availability("android").await,
            json!({ "platform": "android", "available": true })
        );
        let ready = host.ensure_ready().await;
        let ios = catalog_device(&ready, 0).await;
        let android = catalog_device(&ready, 1).await;
        assert_eq!(boot(&ready, &ios).await.unwrap(), "session-1");
        assert_eq!(boot(&ready, &android).await.unwrap(), "session-2");
        assert_eq!(
            expo.named("T3CreateEasSimulatorSession")[1]["input"]["platform"],
            "ANDROID"
        );
        let running = catalog_device(&ready, 3).await;
        assert_eq!(running.id, "session-2");
        assert_eq!(running.platform, "android");

        let binding = ready
            .devices
            .agent_endpoint("session-2")
            .await
            .unwrap()
            .unwrap();
        assert_eq!(binding.agent_device_id.as_deref(), Some("emulator-5554"));
        assert_eq!(
            ready.devices.screenshot(&running).await.unwrap(),
            [137, 80, 78, 71]
        );
        assert_eq!(
            lock(&expo.previews)[1..],
            [
                "GET /vendor/serve-emu/api",
                "POST /vendor/serve-emu/api/screenshot?device=emulator-5554",
            ]
        );
        let routed = upstream(
            &ready,
            "/vendor/serve-emu/webrtc/offer",
            "device=session-2&hostId=eas",
        )
        .await
        .unwrap();
        assert_eq!(
            routed.url,
            "https://preview.test/vendor/serve-emu/webrtc/offer?device=emulator-5554&hostId=eas"
        );
        assert_eq!(routed.headers["authorization"], "Bearer preview-token");
        assert_eq!(routed.protocols, ["serve-emu.token.preview-token"]);
        // Each session answers only on its own platform's stream.
        assert_eq!(
            upstream(&ready, "/vendor/serve-emu/api", "device=session-1").await,
            None
        );
        assert_eq!(
            upstream(&ready, "/vendor/serve-sim/api", "device=session-2").await,
            None
        );
    }

    fn limit_of(max_concurrent_sessions: u64) -> Setup {
        Setup {
            max_concurrent_sessions,
            ..Setup::default()
        }
    }

    #[tokio::test]
    async fn refuses_to_start_past_its_session_limit() {
        let (_dir, path) = state_dir();
        let expo = Arc::new(FakeExpo::default());
        let host = make_host(&expo, &path, &limit_of(1));
        let ready = host.ensure_ready().await;
        let device = catalog_device(&ready, 0).await;
        boot(&ready, &device).await.unwrap();
        assert_eq!(
            boot(&ready, &device).await.unwrap_err(),
            "Expo Simulators is limited to 1 running session. Close one in the Device panel first."
        );
        assert_eq!(expo.named("T3CreateEasSimulatorSession").len(), 1);
    }

    #[tokio::test]
    async fn tells_concurrent_sessions_apart_by_session_id() {
        let (_dir, path) = state_dir();
        let expo = Arc::new(FakeExpo::default());
        let host = make_host(&expo, &path, &Setup::default());
        let ready = host.ensure_ready().await;
        let device = catalog_device(&ready, 0).await;
        assert_eq!(boot(&ready, &device).await.unwrap(), "session-1");
        assert_eq!(boot(&ready, &device).await.unwrap(), "session-2");
        assert_eq!(
            ids(&ready).await,
            ["eas-ios", "eas-android", "session-1", "session-2"]
        );
        let routed = upstream(
            &ready,
            "/vendor/serve-sim/api",
            "device=session-2&hostId=eas",
        )
        .await
        .unwrap();
        assert_eq!(
            routed.url,
            "https://preview.test/api?device=UDID-1&hostId=eas"
        );

        ready
            .devices
            .shutdown(json!({ "id": "session-1", "platform": "ios" }))
            .await
            .unwrap();
        assert_eq!(expo.stopped(), ["session-1"]);
        assert_eq!(ids(&ready).await, ["eas-ios", "eas-android", "session-2"]);
        host.close().await;
        assert_eq!(expo.stopped(), ["session-1", "session-2"]);
    }

    #[tokio::test]
    async fn keeps_a_refused_record_without_counting_it_after_a_restart() {
        let (_dir, path) = state_dir();
        let ledger = std::path::Path::new(&path)
            .join("device")
            .join("eas")
            .join("eas.json");
        // Expo refuses the create and lists nothing.
        let expo = Arc::new(FakeExpo {
            reject_create: true,
            omit_created_from_active: true,
            ..FakeExpo::default()
        });
        let first = make_host(&expo, &path, &limit_of(1));
        let ready = first.ensure_ready().await;
        let device = catalog_device(&ready, 0).await;
        boot(&ready, &device).await.unwrap_err();
        let entries: Value =
            serde_json::from_str(&std::fs::read_to_string(&ledger).unwrap()).unwrap();
        assert_eq!(entries.as_array().unwrap().len(), 1);
        assert_eq!(entries[0]["refused"], true);
        first.close().await;
        // A later server cannot even list the app: the record must not hold a slot.
        let later = Arc::new(FakeExpo {
            fail_list: true,
            ..FakeExpo::default()
        });
        let restarted = make_host(&later, &path, &limit_of(1));
        let ready = restarted.ensure_ready().await;
        let device = catalog_device(&ready, 0).await;
        assert_eq!(boot(&ready, &device).await.unwrap(), "session-1");
    }

    #[tokio::test]
    async fn does_not_sweep_a_replacement_from_a_listing_in_flight() {
        let (_dir, path) = state_dir();
        let expo = Arc::new(FakeExpo {
            session_gate: Some(Gate::default()),
            ..FakeExpo::default()
        });
        let setup = Setup::default();
        let old = make_host(&expo, &path, &setup);
        let old_ready = old.ensure_ready().await;
        let device = catalog_device(&old_ready, 0).await;
        assert_eq!(boot(&old_ready, &device).await.unwrap(), "session-1");
        // Long enough that the listing reads the session's status and a sweep is due.
        setup.clock.fetch_add(120_000, Ordering::SeqCst);
        expo.session_gate_armed.store(true, Ordering::SeqCst);
        let listing = tokio::spawn({
            let ready = old_ready.clone();
            async move { ready.devices.list().await.map(|_| ()).is_ok() }
        });
        let gate = expo.session_gate.as_ref().unwrap();
        gate.requested.notified().await;
        // Settings saved while the old listing waits on Expo.
        old.close().await;
        let replacement = make_host(&expo, &path, &setup);
        let ready = replacement.ensure_ready().await;
        let device = catalog_device(&ready, 0).await;
        assert_eq!(boot(&ready, &device).await.unwrap(), "session-2");
        gate.release.notify_one();
        assert!(listing.await.unwrap());
        assert_eq!(expo.stopped(), ["session-1"]);
    }

    #[tokio::test]
    async fn leaves_admission_to_expo_create() {
        let (_dir, path) = state_dir();
        let expo = Arc::new(FakeExpo::default());
        let host = make_host(&expo, &path, &Setup::default());
        let ready = host.ensure_ready().await;
        let device = catalog_device(&ready, 0).await;
        assert_eq!(boot(&ready, &device).await.unwrap(), "session-1");
        assert_eq!(expo.named("T3CreateEasSimulatorSession").len(), 1);
    }

    #[tokio::test]
    async fn stops_the_session_a_refused_create_made_anyway() {
        let (_dir, path) = state_dir();
        // Expo refuses the create but lists a session by its name.
        let expo = Arc::new(FakeExpo {
            reject_create: true,
            ..FakeExpo::default()
        });
        let host = make_host(&expo, &path, &limit_of(1));
        let ready = host.ensure_ready().await;
        let device = catalog_device(&ready, 0).await;
        assert_eq!(
            boot(&ready, &device).await.unwrap_err(),
            "Expo could not start a simulator session: Device run sessions are not enabled for this account."
        );
        assert_eq!(expo.stopped(), ["orphan"]);
    }

    #[tokio::test]
    async fn refuses_to_start_without_the_record() {
        let (_dir, path) = state_dir();
        // A directory where the ledger file should be: it can be neither read nor written.
        std::fs::create_dir_all(
            std::path::Path::new(&path)
                .join("device")
                .join("eas")
                .join("eas.json"),
        )
        .unwrap();
        let expo = Arc::new(FakeExpo::default());
        let host = make_host(&expo, &path, &Setup::default());
        let ready = host.ensure_ready().await;
        let device = catalog_device(&ready, 0).await;
        let failure = boot(&ready, &device).await.unwrap_err();
        assert!(failure.contains("could not be read"));
        assert!(expo.named("T3CreateEasSimulatorSession").is_empty());
    }

    #[tokio::test]
    async fn keeps_a_session_it_could_not_stop_counted_listed_and_retried() {
        let (_dir, path) = state_dir();
        let expo = Arc::new(FakeExpo::default());
        expo.fail_stop.store(true, Ordering::SeqCst);
        let host = make_host(&expo, &path, &limit_of(1));
        let ready = host.ensure_ready().await;
        let device = catalog_device(&ready, 0).await;
        boot(&ready, &device).await.unwrap();
        ready
            .devices
            .shutdown(json!({ "id": "session-1" }))
            .await
            .unwrap_err();
        assert!(ids(&ready).await.contains(&"session-1".to_string()));
        assert!(
            boot(&ready, &device)
                .await
                .unwrap_err()
                .contains("limited to 1 running session")
        );
        expo.fail_stop.store(false, Ordering::SeqCst);
        ids(&ready).await;
        assert_eq!(ids(&ready).await, ["eas-ios", "eas-android"]);
        assert!(
            expo.stopped()
                .iter()
                .filter(|id| *id == "session-1")
                .count()
                >= 2
        );
    }

    #[tokio::test]
    async fn lets_go_of_a_stopping_session_expo_has_ended() {
        let (_dir, path) = state_dir();
        let expo = Arc::new(FakeExpo::default());
        expo.fail_stop.store(true, Ordering::SeqCst);
        let host = make_host(&expo, &path, &limit_of(1));
        let ready = host.ensure_ready().await;
        let device = catalog_device(&ready, 0).await;
        boot(&ready, &device).await.unwrap();
        ready
            .devices
            .shutdown(json!({ "id": "session-1" }))
            .await
            .unwrap_err();
        assert!(ids(&ready).await.contains(&"session-1".to_string()));
        // Expo ended it by itself: the stop keeps failing, but the status says so.
        *lock(&expo.status) = Some("STOPPED");
        assert_eq!(ids(&ready).await, ["eas-ios", "eas-android"]);
        *lock(&expo.status) = None;
        assert_eq!(boot(&ready, &device).await.unwrap(), "session-2");
    }

    #[tokio::test]
    async fn reports_ios_unavailable_on_a_server_with_no_expo_credential() {
        let (_dir, path) = state_dir();
        let expo = Arc::new(FakeExpo::default());
        let setup = Setup {
            token: Arc::new(Mutex::new(Ok(String::new()))),
            ..Setup::default()
        };
        let host = make_host(&expo, &path, &setup);
        let summary = host.summary().await;
        let ios = &summary["platforms"][0];
        assert_eq!(ios["platform"], "ios");
        assert_eq!(ios["available"], false);
        assert!(
            ios["reason"]
                .as_str()
                .unwrap()
                .contains("No Expo credential on the server")
        );
    }

    #[tokio::test]
    async fn keeps_an_unresolved_session_until_its_stop_succeeds() {
        let (_dir, path) = state_dir();
        let expo = Arc::new(FakeExpo::default());
        expo.fail_stop.store(true, Ordering::SeqCst);
        let host = make_host(&expo, &path, &limit_of(1));
        lock(&host.host.state)
            .unresolved
            .insert("orphan".to_string(), "session-9".to_string());
        let api = host.host.api_for_stop().await.ok().unwrap();
        host.host
            .retry_unresolved(&api, "orphan", "session-9")
            .await;
        assert!(lock(&host.host.state).unresolved.contains_key("orphan"));
        expo.fail_stop.store(false, Ordering::SeqCst);
        host.host
            .retry_unresolved(&api, "orphan", "session-9")
            .await;
        assert!(lock(&host.host.state).unresolved.is_empty());
    }

    #[tokio::test]
    async fn asks_for_an_expo_project_before_starting_anything() {
        let (_dir, path) = state_dir();
        let expo = Arc::new(FakeExpo::default());
        let setup = Setup {
            app_id: None,
            ..Setup::default()
        };
        let host = make_host(&expo, &path, &setup);
        let ready = host.ensure_ready().await;
        let device = catalog_device(&ready, 0).await;
        let failure = boot(&ready, &device).await.unwrap_err();
        assert!(failure.contains("Choose one for this host in Settings"));
        assert!(expo.named("T3CreateEasSimulatorSession").is_empty());
    }

    #[tokio::test]
    async fn stops_a_session_still_starting_when_the_host_stops() {
        let (_dir, path) = state_dir();
        let expo = Arc::new(FakeExpo {
            preview_gate: Some(Gate::default()),
            ..FakeExpo::default()
        });
        let host = make_host(&expo, &path, &Setup::default());
        let ready = host.ensure_ready().await;
        let device = catalog_device(&ready, 0).await;
        let booting = tokio::spawn({
            let ready = ready.clone();
            async move { boot(&ready, &device).await }
        });
        expo.preview_gate
            .as_ref()
            .unwrap()
            .requested
            .notified()
            .await;
        // Never released: stopping must not wait for the session to become ready.
        host.stop_all().await;
        assert_eq!(expo.stopped(), ["session-1"]);
        let failure = booting.await.unwrap().unwrap_err();
        assert!(failure.contains("was stopped while the session started"));
        assert_eq!(ids(&ready).await, ["eas-ios", "eas-android"]);
    }

    #[tokio::test]
    async fn starts_nothing_while_it_closes() {
        in_time(async {
            let (_dir, path) = state_dir();
            let expo = Arc::new(FakeExpo {
                stop_gate: Some(Gate::default()),
                ..FakeExpo::default()
            });
            let host = make_host(&expo, &path, &Setup::default());
            let ready = host.ensure_ready().await;
            let device = catalog_device(&ready, 0).await;
            assert_eq!(boot(&ready, &device).await.unwrap(), "session-1");
            let closing = tokio::spawn({
                let host = Arc::clone(&host);
                async move { host.close().await }
            });
            let gate = expo.stop_gate.as_ref().unwrap();
            gate.requested.notified().await;
            // The starts were waited for already, so nothing would stop this session.
            let failure = boot(&ready, &device).await.unwrap_err();
            assert_eq!(
                failure,
                "Expo Simulators was stopped while the session started."
            );
            gate.release.notify_one();
            closing.await.unwrap();
            assert_eq!(expo.named("T3CreateEasSimulatorSession").len(), 1);
            assert_eq!(expo.stopped(), ["session-1"]);
            assert!(boot(&ready, &device).await.is_err());
            assert_eq!(expo.named("T3CreateEasSimulatorSession").len(), 1);
        })
        .await;
    }

    #[tokio::test]
    async fn stops_without_waiting_for_the_credential_of_a_start() {
        in_time(async {
            let (_dir, path) = state_dir();
            let expo = Arc::new(FakeExpo::default());
            let asked = Arc::new(Notify::new());
            let (asks, is_first) = (Arc::clone(&asked), AtomicBool::new(true));
            let credential: ResolveCredential = Arc::new(move || {
                let hangs = is_first.swap(false, Ordering::SeqCst);
                asks.notify_one();
                Box::pin(async move {
                    if hangs {
                        std::future::pending::<()>().await;
                    }
                    Err(Defect::new("Error", "locked"))
                })
            });
            let setup = Setup {
                credential: Some(credential),
                ..Setup::default()
            };
            let host = make_host(&expo, &path, &setup);
            let device = catalog_devices().remove(0);
            let booting = tokio::spawn(Arc::clone(&host).boot(device, None));
            asked.notified().await;
            host.stop_all().await;
            assert_eq!(
                booting.await.unwrap().unwrap_err().to_string(),
                "Expo Simulators was stopped while the session started."
            );
            assert!(lock(&expo.calls).is_empty());
        })
        .await;
    }

    #[tokio::test]
    async fn logs_that_it_cannot_read_the_record_of_leftovers() {
        let logged = Logged::default();
        let _subscriber = tracing::subscriber::set_default(logged.clone());
        let (_dir, path) = state_dir();
        let expo = Arc::new(FakeExpo::default());
        let host = make_host(&expo, &path, &Setup::default());
        let ledger = std::path::PathBuf::from(host.host.ledger_path());
        std::fs::create_dir_all(ledger.parent().unwrap()).unwrap();
        std::fs::write(&ledger, "oops").unwrap();
        let api = host.host.api().await.unwrap();
        host.host.reap_leftovers(&api, host.now()).await;
        let logged = lock(&logged.0).clone();
        assert!(
            logged.contains("Could not stop recorded Expo Simulators sessions"),
            "{logged}"
        );
        assert!(logged.contains("could not be read"), "{logged}");
        assert!(expo.stopped().is_empty());
    }

    #[tokio::test]
    async fn keeps_the_order_and_the_repeats_of_a_routed_query() {
        let (_dir, path) = state_dir();
        let expo = Arc::new(FakeExpo::default());
        let host = make_host(&expo, &path, &Setup::default());
        let ready = host.ensure_ready().await;
        let device = catalog_device(&ready, 0).await;
        boot(&ready, &device).await.unwrap();
        // `URLSearchParams.set` drops every `device` but the first.
        let query = "x=2&device=session-1&x=1&device=other&a=b*~";
        let routed = upstream(&ready, "/vendor/serve-sim/api", query).await;
        assert_eq!(
            routed.unwrap().url,
            "https://preview.test/api?x=2&device=UDID-1&x=1&a=b*%7E"
        );
    }

    /// What a client is told when a session of `expo` does not start.
    async fn failed_start(expo: FakeExpo) -> Value {
        let (_dir, path) = state_dir();
        let host = make_host(&Arc::new(expo), &path, &Setup::default());
        let settings = json!({ "enableDeviceSupport": true });
        let service = service_on(settings, [host.device_host()], None, None).await;
        let input = json!({
            "threadId": "t1",
            "hostId": "eas",
            "deviceId": "eas-ios",
            "platform": "ios",
        });
        service.open(input, None).await.unwrap_err().0
    }

    // The causes are what `Schema.Defect` makes of the same failures in Node.
    #[tokio::test(start_paused = true)]
    async fn says_why_a_session_did_not_start_as_node_does() {
        let refused = failed_start(FakeExpo {
            reject_create: true,
            ..FakeExpo::default()
        });
        let refused = refused.await;
        assert_eq!(refused["_tag"], "DeviceHostUnavailableError");
        assert_eq!(
            refused["cause"],
            json!({
                "name": "ExpoApiError",
                "message": "Expo could not start a simulator session: Device run sessions are not enabled for this account.",
            })
        );

        let ended = failed_start(FakeExpo {
            status: Mutex::new(Some("ERRORED")),
            ..FakeExpo::default()
        });
        let ended = ended.await;
        assert_eq!(ended["_tag"], "DeviceBootError");
        assert_eq!(ended["reason"], "launch_failed");
        assert_eq!(
            ended["cause"],
            json!({
                "name": "Error",
                "message": "Expo Simulators session ended (ERRORED) before it was ready",
            })
        );

        for (status, body, name, message) in [
            (
                502,
                "bad",
                "HttpClientError",
                "StatusCode: non 2xx status code (502 GET https://preview.test/api)",
            ),
            (
                200,
                "nojson",
                "HttpClientError",
                "Decode error (200 GET https://preview.test/api)",
            ),
            (200, "{}", "SchemaError", "Missing key\n  at [\"device\"]"),
            (
                200,
                r#"{"device":""}"#,
                "SchemaError",
                "Expected a value with a length of at least 1\n  at [\"device\"]",
            ),
            (
                200,
                r#"{"device":3}"#,
                "SchemaError",
                "Expected string\n  at [\"device\"]",
            ),
            (200, "null", "SchemaError", "Expected object"),
        ] {
            let failed = failed_start(FakeExpo {
                preview_answer: Some((status, body)),
                ..FakeExpo::default()
            });
            let failed = failed.await;
            assert_eq!(failed["_tag"], "DeviceBootError", "{body}");
            assert_eq!(failed["cause"]["name"], name, "{body}");
            assert_eq!(failed["cause"]["message"], message, "{body}");
        }
    }

    #[tokio::test]
    async fn releases_each_threads_agent_session_on_close_and_keeps_the_session_running() {
        in_time(async {
            let (_dir, path) = state_dir();
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let expo = Arc::new(FakeExpo {
                agent_url: Some(format!("http://{}", listener.local_addr().unwrap())),
                ..FakeExpo::default()
            });
            let releases: Arc<Mutex<Vec<Value>>> = Arc::default();
            let agent_fails = Arc::new(AtomicBool::new(false));
            let (seen, fails) = (Arc::clone(&releases), Arc::clone(&agent_fails));
            tokio::spawn(serve_agent(listener, "agent-token", move |request| {
                assert_eq!(request["params"]["command"], "close");
                lock(&seen).push(request["params"]["session"].clone());
                let answer = if fails.load(Ordering::SeqCst) {
                    (502, "bad gateway".to_string())
                } else {
                    (200, json!({ "result": { "ok": true } }).to_string())
                };
                Box::pin(async move { answer })
            }));
            let host = make_host(&expo, &path, &Setup::default());
            let settings = json!({ "enableDeviceSupport": true, "enableAgentDeviceAccess": true });
            let service = service_on(
                settings,
                [host.device_host()],
                Some(Arc::new(|_, _, _| {
                    Box::pin(async { Ok("/eas-agent.json".to_string()) })
                })),
                None,
            )
            .await;
            let open = |thread: &str, device: &str| {
                let input = json!({
                    "threadId": thread,
                    "hostId": "eas",
                    "deviceId": device,
                    "platform": "ios",
                });
                service.open(input, None)
            };
            let threads = || -> Vec<Value> {
                let state = service.state();
                let sessions = state["sessions"].as_array().unwrap().iter();
                sessions
                    .map(|session| session["threadId"].clone())
                    .collect()
            };
            assert_eq!(
                open("first", "eas-ios").await.unwrap()["deviceId"],
                "session-1"
            );
            open("second", "session-1").await.unwrap();
            let first = service.agent_target("first", "eas", "session-1").await;
            let first = first.unwrap().args[3].clone();
            let second = service.agent_target("second", "eas", "session-1").await;
            let second = second.unwrap().args[3].clone();

            service.close(json!({ "threadId": "first" })).await.unwrap();
            assert_eq!(*lock(&releases), [first.as_str()]);
            assert_eq!(threads(), ["second"]);

            agent_fails.store(true, Ordering::SeqCst);
            let close = json!({ "threadId": "second", "shutdown": false });
            assert!(service.close(close.clone()).await.is_err());
            assert_eq!(threads(), ["second"]);

            agent_fails.store(false, Ordering::SeqCst);
            service.close(close).await.unwrap();
            assert_eq!(*lock(&releases), [first, second.clone(), second]);
            assert!(threads().is_empty());
            assert!(!expo.stopped().contains(&"session-1".to_string()));
            let state = service.state();
            let mut devices = state["devices"].as_array().unwrap().iter();
            let running = devices.find(|device| device["id"] == "session-1");
            assert_eq!(running.unwrap()["booted"], true);
        })
        .await;
    }
}
