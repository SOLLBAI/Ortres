//! Port of `apps/server/src/device/EasDeviceHost.ts` lines 468–942 (part 2 of 2): the session
//! limit, starting and stopping sessions, the device operations and the `DeviceHost` itself.

// The callbacks mirror the TS services one to one.
#![allow(clippy::type_complexity)]

use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use futures::StreamExt;
use serde_json::{Value, json};
use tokio::sync::{RwLock, watch};
use tokio::task::JoinHandle;

use super::{
    DeviceBootError, DeviceHostUnavailableError, DevicePlatform, EasDeviceHost, LedgerEntry,
    PLATFORMS, PREVIEW_TIMEOUT, REAP_INTERVAL_MS, RunningSession, STATUS_TTL_MS, STOP_CONCURRENCY,
    TRANSIENT_RETRY_SPACING, TRANSIENT_RETRY_TIMES, UNCERTAIN_CREATE_MS, catalog_devices,
    decode_path_segment, platform_spec, remote_device_id, resolve_saved_expo_credential_in,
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
use crate::device::expo_api::{CreateEasSessionInput, ExpoApi};

type BoxError = Box<dyn std::error::Error + Send + Sync>;
type Action<T> = Pin<Box<dyn Future<Output = T> + Send>>;

const HUB_ORIGIN: &str = "https://api.expo.dev";

/// `previewDevice` over `client`: asks the preview host for its own id of its device.
pub fn preview_device(client: reqwest::Client) -> PreviewDevice {
    Arc::new(move |origin, token, platform| {
        let client = client.clone();
        Box::pin(async move {
            let url = format!("{origin}{}/api", platform_spec(platform).preview_prefix);
            let mut attempts = 0;
            loop {
                let request = async {
                    let response = client
                        .get(&url)
                        .bearer_auth(&token)
                        .send()
                        .await
                        .and_then(reqwest::Response::error_for_status)
                        .map_err(|error| error.to_string())?;
                    let api: Value = response.json().await.map_err(|error| error.to_string())?;
                    remote_device_id(platform, &api)
                        .ok_or_else(|| "The preview host named no device.".to_string())
                };
                let result = tokio::time::timeout(PREVIEW_TIMEOUT, request)
                    .await
                    .unwrap_or_else(
                        |_| Err("The preview host did not answer in time.".to_string()),
                    );
                match result {
                    Err(_) if attempts < TRANSIENT_RETRY_TIMES => {
                        attempts += 1;
                        tokio::time::sleep(TRANSIENT_RETRY_SPACING).await;
                    }
                    result => return result,
                }
            }
        })
    })
}

/// `previewDevice`: (origin, token, platform).
pub type PreviewDevice =
    Arc<dyn Fn(String, String, DevicePlatform) -> Action<Result<String, String>> + Send + Sync>;

pub type HostEnvironment = Arc<dyn Fn() -> (HashMap<String, String>, String) + Send + Sync>;

/// What `make` takes from its environment besides what part 1 holds.
pub struct EasSessionOptions {
    pub max_concurrent_sessions: u64,
    pub max_session_minutes: i64,
    pub idle_minutes: i64,
    pub app_id: Option<String>,
    pub resolve_secret: Arc<dyn Fn(&str) -> Result<String, String> + Send + Sync>,
    /// `previewDevice`: the preview host's own id for its device (origin, token, platform).
    pub preview_device: PreviewDevice,
    /// `HostProcess.Environment` and `HostProcess.HomeDirectory`, which name a server's own
    /// Expo login.
    pub host_environment: HostEnvironment,
    /// POSTs to the URL with the bearer token and returns the body of a successful response.
    pub screenshot: Arc<dyn Fn(String, String) -> Action<Result<Vec<u8>, String>> + Send + Sync>,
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
    /// Held for reading by every start, so stopping can wait for their cleanup.
    starts: Arc<RwLock<()>>,
    background: Mutex<Vec<JoinHandle<()>>>,
    ready: AtomicBool,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn request_failed(operation: &str, cause: String) -> BoxError {
    Box::new(DeviceOperationError {
        operation: operation.to_string(),
        reason: "request_failed".to_string(),
        exit_code: None,
        cause: Value::String(cause),
    })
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
            starts: Arc::new(RwLock::new(())),
            background: Mutex::new(Vec::new()),
            ready: AtomicBool::new(false),
        })
    }

    fn now(&self) -> u64 {
        (self.options.now_ms)()
    }

    fn api(&self) -> Result<ExpoApi, DeviceHostUnavailableError> {
        self.host.api(
            Some(&self.host.config.access_token),
            &*self.options.resolve_secret,
        )
    }

    fn api_for_stop(&self) -> Result<ExpoApi, DeviceHostUnavailableError> {
        self.api().or_else(|error| self.host.api_for_stop(&error))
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

    fn reserve_slot(&self, name: &str) -> Result<(), DeviceHostUnavailableError> {
        let mut state = lock(&self.host.state);
        let pending = state.unresolved.len() + state.uncertain.len();
        let taken = state.sessions.len() + state.starting.len() + pending;
        let max = self.options.max_concurrent_sessions;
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
        let expo = self.api()?;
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
        let app_id = self.options.app_id.clone().or_else(|| {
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
                max_run_time_minutes: self.options.max_session_minutes,
                max_idle_time_minutes: self.options.idle_minutes,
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
                let message = error.message();
                return Err(Box::new(
                    self.host.unavailable(message.clone(), Some(message)),
                ));
            }
        };
        let mut epoch = self.epoch.subscribe();
        let tracked = tokio::select! {
            biased;
            _ = epoch.wait_for(|epoch| *epoch != started_in) => {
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
        let failed = |cause: String| DeviceBootError {
            host_id: self.host.config.id.clone(),
            device_id: session_id.to_string(),
            reason: "launch_failed".to_string(),
            cause,
        };
        let endpoints = self.host.await_running(expo, session_id).await?;
        let Some(preview) = endpoints.preview else {
            return Err(Box::new(failed(
                "Expo Simulators returned no preview endpoint".to_string(),
            )));
        };
        let origin = reqwest::Url::parse(&preview.url)
            .map_err(|error| failed(error.to_string()))?
            .origin()
            .ascii_serialization();
        let remote_device_id =
            (self.options.preview_device)(origin.clone(), preview.token.clone(), platform)
                .await
                .map_err(failed)?;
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
        let Ok(expo) = self.api_for_stop() else {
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
    async fn stop_tracked(&self, expo: &ExpoApi, session: &RunningSession) -> Result<(), BoxError> {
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
        let stopped = match self.api_for_stop() {
            Ok(expo) => self.stop_tracked(&expo, &session).await,
            Err(error) => Err(Box::new(error) as BoxError),
        };
        stopped.map_err(|error| request_failed("shutdown", error.to_string()))
    }

    async fn screenshot(&self, device: HostDevice) -> Result<Vec<u8>, BoxError> {
        let Some(session) = self.session_for(&device.id) else {
            return Err(request_failed(
                "screenshot",
                "The Expo Simulator is not running".to_string(),
            ));
        };
        let url = format!(
            "{}{}/api/screenshot?device={}",
            session.preview_origin,
            platform_spec(session.platform).preview_prefix,
            encode_uri_component(&session.remote_device_id)
        );
        let request = (self.options.screenshot)(url, session.preview_token);
        match tokio::time::timeout(PREVIEW_TIMEOUT, request).await {
            Ok(result) => result.map_err(|cause| request_failed("screenshot", cause)),
            Err(elapsed) => Err(request_failed("screenshot", elapsed.to_string())),
        }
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
    fn upstream(&self, hub_path: &str, search: &BTreeMap<String, String>) -> Option<HubUpstream> {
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
            None => search.get("device").cloned(),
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
        let mut params = search.clone();
        if let Some(device) = params.get_mut("device") {
            device.clone_from(&session.remote_device_id);
        }
        let mut url = reqwest::Url::parse(&session.preview_origin).ok()?;
        let query = if params.is_empty() {
            String::new()
        } else {
            url.query_pairs_mut().extend_pairs(&params);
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
                if let Ok(expo) = this.api() {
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
        let Ok(expo) = self.api_for_stop() else {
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
        self.stop_all().await;
        // Under the ledger lock, so a write still in flight lands before a replacement writes
        // its own, which that write would overwrite.
        let _permit = self.host.ledger_lock.lock().await;
        lock(&self.host.state).closed = true;
    }

    /// Each server signs in on its own, so one with no Expo credential answers for itself.
    /// Reading the credential is local; whether Expo accepts it is only known once a session
    /// starts.
    fn platform_availability(&self, platform: &str) -> Value {
        let (environment, home) = (self.options.host_environment)();
        match resolve_saved_expo_credential_in(
            Some(&self.host.config.access_token),
            &*self.options.resolve_secret,
            &environment,
            &home,
        ) {
            Ok(_) => json!({ "platform": platform, "available": true }),
            Err(reason) => {
                json!({ "platform": platform, "available": false, "reason": reason })
            }
        }
    }

    fn summary(&self) -> Value {
        json!({
            "id": self.host.config.id,
            "label": self.host.config.label,
            "kind": "eas",
            "platforms": [
                self.platform_availability("ios"),
                self.platform_availability("android"),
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
                Box::pin(async move { Ok(this.summary()) })
            }),
            inspect: None,
            platform_availability: Arc::new(move |platform: String| {
                let this = Arc::clone(&availability);
                Box::pin(async move { this.platform_availability(&platform) })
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
    use crate::device::eas_device_host::{EasDeviceHostConfig, HttpClientFn};
    use crate::device::expo_api::HttpClientResponse;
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
        session_gate: Option<Gate>,
        session_gate_armed: AtomicBool,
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
                    respond(
                        200,
                        json!({ "data": { "deviceRunSessions": { "byId": {
                            "id": variables["id"],
                            "status": status,
                            "remoteConfig": {
                                "__typename": "AgentDeviceRunSessionRemoteConfig",
                                "agentDeviceRemoteSessionUrl": "https://agent.test",
                                "agentDeviceRemoteSessionToken": "agent-token",
                                "webPreviewToken": "preview-token",
                                "previewApiUrl": "https://preview.test?token=preview-token",
                            },
                        } } } }),
                    )
                }
                _ => {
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
        access_token: &'static str,
        app_id: Option<&'static str>,
        max_concurrent_sessions: u64,
        secret: Arc<Mutex<Result<String, String>>>,
        clock: Arc<AtomicU64>,
    }

    impl Default for Setup {
        fn default() -> Self {
            Self {
                access_token: "expo-token",
                app_id: Some(APP_ID),
                max_concurrent_sessions: 2,
                secret: Arc::new(Mutex::new(Ok("expo-token".to_string()))),
                clock: Arc::new(AtomicU64::new(1_000_000_000)),
            }
        }
    }

    fn make_host(expo: &Arc<FakeExpo>, state_dir: &str, setup: &Setup) -> Arc<EasSessions> {
        let fake = Arc::clone(expo);
        let http: HttpClientFn = Arc::new(move |request| {
            let fake = Arc::clone(&fake);
            Box::pin(async move {
                assert_eq!(request.headers["authorization"], "Bearer expo-token");
                Ok(fake.answer(request.body.unwrap()).await)
            })
        });
        let config = EasDeviceHostConfig {
            id: "eas".to_string(),
            label: "Expo Simulators".to_string(),
            access_token: setup.access_token.to_string(),
            max_sessions: None,
        };
        let host = Arc::new(EasDeviceHost::make(config, state_dir.to_string(), http));
        let secret = Arc::clone(&setup.secret);
        let preview = Arc::clone(expo);
        let screenshot = Arc::clone(expo);
        let clock = Arc::clone(&setup.clock);
        let random = AtomicUsize::new(0);
        EasSessions::new(
            host,
            EasSessionOptions {
                max_concurrent_sessions: setup.max_concurrent_sessions,
                max_session_minutes: 25,
                idle_minutes: 5,
                app_id: setup.app_id.map(str::to_string),
                resolve_secret: Arc::new(move |_| lock(&secret).clone()),
                preview_device: Arc::new(move |origin, token, platform| {
                    let preview = Arc::clone(&preview);
                    Box::pin(async move {
                        assert_eq!(origin, "https://preview.test");
                        assert_eq!(token, "preview-token");
                        let (path, device) = match platform {
                            DevicePlatform::Ios => ("/api", "UDID-1"),
                            DevicePlatform::Android => ("/vendor/serve-emu/api", "emulator-5554"),
                        };
                        lock(&preview.previews).push(path.to_string());
                        if let Some(gate) = &preview.preview_gate {
                            gate.pass().await;
                        }
                        Ok(device.to_string())
                    })
                }),
                screenshot: Arc::new(move |url, token| {
                    let screenshot = Arc::clone(&screenshot);
                    Box::pin(async move {
                        assert_eq!(token, "preview-token");
                        let path = url.strip_prefix("https://preview.test").unwrap();
                        lock(&screenshot.previews).push(path.to_string());
                        Ok(vec![137, 80, 78, 71])
                    })
                }),
                host_environment: {
                    let home = state_dir.to_string();
                    Arc::new(move || (HashMap::new(), home.clone()))
                },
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

    #[tokio::test]
    async fn reads_its_token_from_the_secret_the_setting_names() {
        let (_dir, path) = state_dir();
        let expo = Arc::new(FakeExpo::default());
        let setup = Setup {
            access_token: "secret:expo#token",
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
            access_token: "secret:expo#token",
            secret: Arc::new(Mutex::new(Err(
                "secret provider \"homelab\" could not be read".to_string(),
            ))),
            ..Setup::default()
        };
        let host = make_host(&expo, &path, &setup);
        let ready = host.ensure_ready().await;
        let device = catalog_device(&ready, 0).await;
        let failure = boot(&ready, &device).await.unwrap_err();
        assert!(failure.contains("secret provider \"homelab\""));
        assert!(expo.named("T3CreateEasSimulatorSession").is_empty());
    }

    #[tokio::test]
    async fn still_stops_its_sessions_when_the_secret_becomes_unreadable() {
        let (_dir, path) = state_dir();
        let expo = Arc::new(FakeExpo::default());
        let setup = Setup {
            access_token: "secret:expo#token",
            ..Setup::default()
        };
        let host = make_host(&expo, &path, &setup);
        let ready = host.ensure_ready().await;
        let device = catalog_device(&ready, 0).await;
        assert_eq!(boot(&ready, &device).await.unwrap(), "session-1");

        *lock(&setup.secret) = Err("unreadable".to_string());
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
                "/vendor/serve-emu/api",
                "/vendor/serve-emu/api/screenshot?device=emulator-5554",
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
            access_token: "",
            ..Setup::default()
        };
        let host = make_host(&expo, &path, &setup);
        let summary = host.summary();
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
    async fn asks_the_preview_host_for_its_device() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let served = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut chunk = [0; 1024];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let read = socket.read(&mut chunk).await.unwrap();
                assert_ne!(read, 0);
                request.extend_from_slice(&chunk[..read]);
            }
            let body = r#"{"serial":"emulator-5554"}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
            String::from_utf8(request).unwrap()
        });
        let ask = preview_device(reqwest::Client::builder().no_proxy().build().unwrap());
        let device = ask(origin, "preview-token".to_string(), DevicePlatform::Android).await;
        assert_eq!(device.unwrap(), "emulator-5554");
        let request = served.await.unwrap();
        assert!(request.starts_with("GET /vendor/serve-emu/api HTTP/1.1"));
        assert!(request.contains("authorization: Bearer preview-token"));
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
        let api = host.api_for_stop().ok().unwrap();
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
}
