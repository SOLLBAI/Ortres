#![allow(dead_code)]

//! Port of `apps/server/src/device/EasDeviceHost.ts` lines 1–467 (part 1 of 2).
//!
//! Shared constants, platform catalog, ledger types/codec, and the `make`
//! host state (ledger read/write, recorded-session reaping, preview/start
//! polling helpers): `POLL_INTERVAL`, `STATUS_TTL_MS`, `START_TIMEOUT`,
//! `PREVIEW_TIMEOUT`, `decodeServeSimApi`, `decodeServeEmuApi`, `PLATFORMS`,
//! `CATALOG`, `RunningSession`, `LedgerEntry`, `Ledger`, `decodeLedger`,
//! `encodeLedger`, `REAP_INTERVAL_MS`, `RECORD_LIFETIME_MS`,
//! `RECORD_MAX_AGE_MS`, `UNCERTAIN_CREATE_MS`, `TRANSIENT_RETRY`,
//! `decodePathSegment`, `resolveSavedExpoCredential`, `make`. Depends on the
//! `config` (#1021), `DeviceHost` (#1777), `ExpoApi` (#2028), `HostProcess`
//! (#1944), `SecretResolver` (#1937) and `atomicWrite` (#2110) ports; the
//! remaining declarations (lines 468–942) belong to part 2.
//!
//! The contracts device types are not generated into `ortres-types` yet, so
//! the fields this part reads/returns are modelled locally.

pub mod reserve_slot;

use futures::StreamExt;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::device::device_host::AgentDaemonEndpoint;
use crate::device::device_hub_operations::HostDevice;
use crate::device::expo_api::{
    EasSessionEndpoints, ExpoApi, ExpoApiError, ExpoCredential, ExpoInvalidCredentialError,
    make_expo_api, resolve_expo_credential,
};
use crate::server_secret_resolver::SecretResolver;
use crate::settings_secret_value::{SettingsSecretValue, require_settings_secret};

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// `HttpClient.execute` equivalent used by `ExpoApi` (see `expo_api.rs`).
pub type HttpClientFn = crate::device::expo_api::HttpClientFn;

pub const POLL_INTERVAL: Duration = Duration::from_secs(5);
/// How stale a running session's status may get before listing rechecks it.
pub const STATUS_TTL_MS: u64 = 15_000;
/// Expo's own CLI waits this long once a worker picks the session up.
pub const START_TIMEOUT: Duration = Duration::from_secs(15 * 60);
pub const PREVIEW_TIMEOUT: Duration = Duration::from_secs(20);

/// `decodeServeSimApi` (`Schema.Struct({ device: NonEmptyString })`).
pub fn decode_serve_sim_api(value: &Value) -> Option<String> {
    let device = value.get("device")?.as_str()?;
    if device.is_empty() {
        return None;
    }
    Some(device.to_string())
}

/// `decodeServeEmuApi` (`Schema.Struct({ serial: NonEmptyString })`).
pub fn decode_serve_emu_api(value: &Value) -> Option<String> {
    let serial = value.get("serial")?.as_str()?;
    if serial.is_empty() {
        return None;
    }
    Some(serial.to_string())
}

/// `DevicePlatform`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DevicePlatform {
    Ios,
    Android,
}

impl DevicePlatform {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Ios => "ios",
            Self::Android => "android",
        }
    }
}

/// One platform entry of `PLATFORMS`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlatformSpec {
    pub name: &'static str,
    pub hub_prefix: &'static str,
    pub preview_prefix: &'static str,
    pub protocol: &'static str,
}

pub fn platform_spec(platform: DevicePlatform) -> PlatformSpec {
    match platform {
        DevicePlatform::Ios => PlatformSpec {
            name: "iPhone (Expo Simulator)",
            hub_prefix: "/vendor/serve-sim",
            preview_prefix: "",
            protocol: "serve-sim",
        },
        DevicePlatform::Android => PlatformSpec {
            name: "Android (Expo Simulator)",
            hub_prefix: "/vendor/serve-emu",
            preview_prefix: "/vendor/serve-emu",
            protocol: "serve-emu",
        },
    }
}

pub fn remote_device_id(platform: DevicePlatform, api: &Value) -> Option<String> {
    match platform {
        DevicePlatform::Ios => decode_serve_sim_api(api),
        DevicePlatform::Android => decode_serve_emu_api(api),
    }
}

/// `PLATFORMS` keys, in declaration order.
pub const PLATFORMS: [DevicePlatform; 2] = [DevicePlatform::Ios, DevicePlatform::Android];

/// Expo picks the simulator model; one entry starts a session.
pub const CATALOG: [(&str, DevicePlatform); 2] = [
    ("eas-ios", DevicePlatform::Ios),
    ("eas-android", DevicePlatform::Android),
];

pub fn catalog_devices() -> Vec<HostDevice> {
    CATALOG
        .iter()
        .map(|(id, platform)| HostDevice {
            id: id.to_string(),
            platform: platform.as_str().to_string(),
            name: platform_spec(*platform).name.to_string(),
            version: "Cloud".to_string(),
            booted: false,
            physical: false,
        })
        .collect()
}

/// `RunningSession`.
#[derive(Debug, Clone, PartialEq)]
pub struct RunningSession {
    pub session_id: String,
    pub name: String,
    pub platform: DevicePlatform,
    pub remote_device_id: String,
    pub preview_origin: String,
    pub preview_token: String,
    pub agent: AgentDaemonEndpoint,
    /// Set once a stop has been asked for but Expo has not confirmed it.
    pub stopping: bool,
}

/// `LedgerEntry`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LedgerEntry {
    pub name: String,
    #[serde(rename = "appId")]
    pub app_id: String,
    #[serde(rename = "recordedAt")]
    pub recorded_at: f64,
    /// Expo refused the create: nothing should run, but the reaper still looks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<bool>,
}

/// `Ledger` (`Schema.fromJsonString(Schema.Array(LedgerEntry))`).
pub type Ledger = Vec<LedgerEntry>;

pub fn decode_ledger(json: &str) -> Result<Ledger, String> {
    serde_json::from_str(json).map_err(|error| error.to_string())
}

pub fn encode_ledger(entries: &[LedgerEntry]) -> String {
    serde_json::to_string(&entries.to_vec()).unwrap_or_else(|_| "[]".to_string())
}

// How often listing looks for recorded sessions this host no longer tracks.
pub const REAP_INTERVAL_MS: u64 = 60_000;
// Expo's ready queue is unbounded despite its 115-minute session limit and five-minute cleanup.
// Unlisted sessions stop counting after this lifetime; forget their records only once
// confirmed not running or after a day unconfirmed.
pub const RECORD_LIFETIME_MS: u64 = 180 * 60_000;
pub const RECORD_MAX_AGE_MS: u64 = 24 * 60 * 60_000;
// Expo lists a session it made within seconds; a create with an unknown
// outcome stops counting against the limit once it has had this long.
pub const UNCERTAIN_CREATE_MS: u64 = 5 * 60_000;
// One failed request to Expo during a minutes-long start does not end the start.
pub const TRANSIENT_RETRY_TIMES: usize = 3;
/// How many stops, retries or listings run at once.
const STOP_CONCURRENCY: usize = 4;
pub const TRANSIENT_RETRY_SPACING: Duration = Duration::from_secs(2);

/// A malformed escape names no device, so the proxy answers 404 instead of failing.
pub fn decode_path_segment(segment: &str) -> Option<String> {
    percent_decode(segment)
}

fn percent_decode(segment: &str) -> Option<String> {
    let bytes = segment.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if i + 2 >= bytes.len() {
                return None;
            }
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// `EasDeviceHostConfig` without its access token, which [`ResolveCredential`] holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EasDeviceHostConfig {
    pub id: String,
    pub label: String,
    pub app_id: Option<String>,
    pub max_session_minutes: i64,
    pub idle_minutes: i64,
    pub max_concurrent_sessions: u64,
}

/// An error as the contracts carry it (`Schema.Defect`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Defect {
    pub name: &'static str,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cause: Option<Box<Defect>>,
}

impl Defect {
    pub fn new(name: &'static str, message: impl Into<String>) -> Self {
        Self {
            name,
            message: message.into(),
            cause: None,
        }
    }

    fn caused_by(self, cause: Defect) -> Self {
        Self {
            cause: Some(Box::new(cause)),
            ..self
        }
    }
}

impl From<&ExpoApiError> for Defect {
    fn from(error: &ExpoApiError) -> Self {
        Self::new(error.tag(), error.message())
    }
}

/// `DeviceHostUnavailableError` (host-labelled unavailability).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceHostUnavailableError {
    pub host_id: String,
    pub host_label: String,
    pub reason: String,
    pub cause: Option<Defect>,
}

impl std::fmt::Display for DeviceHostUnavailableError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.reason)
    }
}

impl std::error::Error for DeviceHostUnavailableError {}

impl From<DeviceHostUnavailableError> for Defect {
    fn from(error: DeviceHostUnavailableError) -> Self {
        let message = format!("{} is unavailable: {}", error.host_label, error.reason);
        let defect = Self::new("DeviceHostUnavailableError", message);
        match error.cause {
            Some(cause) => defect.caused_by(cause),
            None => defect,
        }
    }
}

/// `DeviceBootError`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceBootError {
    pub host_id: String,
    pub device_id: String,
    pub reason: String,
    pub cause: Defect,
}

impl std::fmt::Display for DeviceBootError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.cause.message)
    }
}

impl std::error::Error for DeviceBootError {}

/// `resolveSavedExpoCredential` with what it reads bound.
pub type ResolveCredential = Arc<
    dyn Fn() -> Pin<Box<dyn Future<Output = Result<ExpoCredential, Defect>> + Send>> + Send + Sync,
>;

/// The Expo credential a host's setting holds or names. Every session bills the account behind
/// it, so a named secret that cannot be read fails rather than falling back to another login.
/// Read on each use, so a rotated or unlocked secret applies without rebuilding the host.
pub fn resolve_saved_expo_credential(
    secrets: Arc<SecretResolver>,
    saved: SettingsSecretValue,
    environment: HashMap<String, String>,
    home: String,
) -> ResolveCredential {
    let login = Arc::new((environment, home));
    Arc::new(move || {
        let (secrets, saved, login) = (Arc::clone(&secrets), saved.clone(), Arc::clone(&login));
        Box::pin(async move {
            let token = require_settings_secret(&*secrets, saved).await;
            let token = token
                .map_err(|error| Defect::new("SettingsSecretUnresolvedError", error.message()))?;
            let (environment, home) = &*login;
            resolve_expo_credential(&token, environment, home).map_err(|error| {
                let is_invalid = error.downcast_ref::<ExpoInvalidCredentialError>().is_some();
                let name = if is_invalid {
                    "ExpoInvalidCredentialError"
                } else {
                    "ExpoNotSignedInError"
                };
                Defect::new(name, error.to_string())
            })
        })
    })
}

#[derive(Default)]
struct HostState {
    sessions: HashMap<String, RunningSession>,
    checked_at: HashMap<String, u64>,
    starting: HashSet<String>,
    unresolved: HashMap<String, String>,
    uncertain: HashMap<String, (LedgerEntry, u64)>,
    epoch: u64,
    closed: bool,
    reaped_at: u64,
}

/// The `make` host: Expo Simulators session host state and ledger helpers.
pub struct EasDeviceHost {
    config: EasDeviceHostConfig,
    state_dir: String,
    http: HttpClientFn,
    resolve_credential: ResolveCredential,
    state: Arc<Mutex<HostState>>,
    ledger_lock: Arc<tokio::sync::Mutex<()>>,
    reap_lock: Arc<tokio::sync::Mutex<()>>,
    start_lock: Arc<tokio::sync::Mutex<()>>,
    last_api: Arc<Mutex<Option<ExpoApi>>>,
}

impl EasDeviceHost {
    pub fn make(
        config: EasDeviceHostConfig,
        state_dir: String,
        http: HttpClientFn,
        resolve_credential: ResolveCredential,
    ) -> Self {
        Self {
            config,
            state_dir,
            http,
            resolve_credential,
            state: Arc::new(Mutex::new(HostState::default())),
            ledger_lock: Arc::new(tokio::sync::Mutex::new(())),
            reap_lock: Arc::new(tokio::sync::Mutex::new(())),
            start_lock: Arc::new(tokio::sync::Mutex::new(())),
            last_api: Arc::new(Mutex::new(None)),
        }
    }

    pub fn config(&self) -> &EasDeviceHostConfig {
        &self.config
    }

    pub fn ledger_path(&self) -> String {
        PathBuf::from(&self.state_dir)
            .join("device")
            .join("eas")
            .join(format!("{}.json", self.config.id))
            .to_string_lossy()
            .into_owned()
    }

    fn unavailable(&self, reason: String, cause: Option<Defect>) -> DeviceHostUnavailableError {
        DeviceHostUnavailableError {
            host_id: self.config.id.clone(),
            host_label: self.config.label.clone(),
            reason,
            cause,
        }
    }

    /// Resolves the Expo API from the saved credential; stopping must not depend on the secret
    /// still being readable, so `api_for_stop` falls back to the last built API.
    pub async fn api(&self) -> Result<ExpoApi, DeviceHostUnavailableError> {
        let credential = (self.resolve_credential)().await;
        let credential =
            credential.map_err(|error| self.unavailable(error.message.clone(), Some(error)))?;
        let api = make_expo_api(self.http.clone(), credential);
        if let Ok(mut last) = self.last_api.lock() {
            *last = Some(api.clone());
        }
        Ok(api)
    }

    pub async fn api_for_stop(&self) -> Result<ExpoApi, DeviceHostUnavailableError> {
        let error = match self.api().await {
            Ok(api) => return Ok(api),
            Err(error) => error,
        };
        let last = self.last_api.lock().ok().and_then(|last| last.clone());
        last.ok_or(error)
    }

    /// A missing ledger is empty; an unreadable one is an error, never an empty list.
    pub fn read_ledger(&self) -> Result<Ledger, DeviceHostUnavailableError> {
        let path = self.ledger_path();
        let contents = match std::fs::read_to_string(&path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => "[]".to_string(),
            Err(error) => {
                return Err(self.unavailable(
                    format!(
                        "The record of running Expo Simulators sessions at {path} could not be read. Fix or remove it."
                    ),
                    Some(Defect::new("PlatformError", error.to_string())),
                ));
            }
        };
        decode_ledger(&contents).map_err(|cause| {
            self.unavailable(
                format!(
                    "The record of running Expo Simulators sessions at {path} could not be read. Fix or remove it."
                ),
                Some(Defect::new("SchemaError", cause)),
            )
        })
    }

    async fn write_ledger<F>(&self, update: F) -> Result<(), DeviceHostUnavailableError>
    where
        F: FnOnce(Vec<LedgerEntry>) -> Vec<LedgerEntry>,
    {
        let _permit = self.ledger_lock.lock().await;
        if self.state.lock().is_ok_and(|state| state.closed) {
            return Err(self.unavailable(
                format!("{} was replaced or removed.", self.config.label),
                None,
            ));
        }
        let entries = update(self.read_ledger()?);
        let path = self.ledger_path();
        ortres_shared::atomic_write::write_file_string_atomically(
            std::path::Path::new(&path),
            &encode_ledger(&entries),
        )
        .map_err(|cause| {
            self.unavailable(
                format!(
                    "The record of running Expo Simulators sessions at {path} could not be written."
                ),
                Some(Defect::new("PlatformError", cause.to_string())),
            )
        })?;
        Ok(())
    }

    async fn mark_refused(&self, name: &str) {
        if let Err(cause) = self
            .write_ledger(|entries| {
                entries
                    .into_iter()
                    .map(|mut entry| {
                        if entry.name == name {
                            entry.refused = Some(true);
                        }
                        entry
                    })
                    .collect()
            })
            .await
        {
            eprintln!(
                "ortresd: Could not update the Expo Simulators session record: {name}: {cause}"
            );
        }
    }

    async fn forget_entry(&self, name: &str) {
        if let Err(cause) = self
            .write_ledger(|entries| {
                entries
                    .into_iter()
                    .filter(|entry| entry.name != name)
                    .collect()
            })
            .await
        {
            eprintln!(
                "ortresd: Could not update the Expo Simulators session record: {name}: {cause}"
            );
        }
    }

    /// Stops a session and, once Expo confirms it, drops it from the ledger.
    async fn stop_session(
        &self,
        expo: &ExpoApi,
        session_id: &str,
        name: &str,
    ) -> Result<(), ExpoApiError> {
        match expo.stop(session_id).await {
            Ok(_) => {
                self.forget_entry(name).await;
                Ok(())
            }
            Err(cause) => {
                eprintln!("ortresd: Could not stop Expo Simulators session: {session_id}: {cause}");
                Err(cause)
            }
        }
    }

    fn owned_names(&self) -> HashSet<String> {
        let Ok(state) = self.state.lock() else {
            return HashSet::new();
        };
        let mut names: HashSet<String> = state
            .sessions
            .values()
            .map(|session| session.name.clone())
            .collect();
        names.extend(state.starting.iter().cloned());
        names.extend(state.unresolved.keys().cloned());
        names
    }

    /// Records a previous server left count against the limit until a sweep
    /// finds them (a fresh one until Expo would have listed it by now), so a
    /// restart cannot start past it.
    pub fn adopt_recorded(&self, now_ms: u64) {
        let Ok(entries) = self.read_ledger() else {
            return;
        };
        let owned = self.owned_names();
        if let Ok(mut state) = self.state.lock() {
            for entry in entries {
                let until = (entry.recorded_at as u64)
                    .saturating_add(UNCERTAIN_CREATE_MS)
                    .max(now_ms);
                if !owned.contains(&entry.name) && entry.refused != Some(true) {
                    state.uncertain.insert(entry.name.clone(), (entry, until));
                }
            }
        }
    }

    /**
     * Stops recorded sessions this host does not own: a previous server's, or
     * a failed or uncertain start's. An uncertain one found (stopped, or
     * unresolved if that failed) or long enough unlisted frees its slot; its
     * record stays until it expires.
     */
    pub async fn reap_leftovers(&self, expo: &ExpoApi, now_ms: u64) {
        let _permit = self.reap_lock.lock().await;
        if self.state.lock().is_ok_and(|state| state.closed) {
            return;
        }
        if let Ok(mut state) = self.state.lock() {
            state.reaped_at = now_ms;
        }
        let entries = match self.read_ledger() {
            Ok(entries) => entries,
            Err(cause) => {
                tracing::warn!(%cause, "Could not stop recorded Expo Simulators sessions");
                return;
            }
        };
        let owned = self.owned_names();
        let leftovers: Vec<LedgerEntry> = entries
            .into_iter()
            .filter(|entry| !owned.contains(&entry.name))
            .collect();
        let (found, listed) = self.stop_recorded(expo, &leftovers).await;
        if let Ok(mut state) = self.state.lock() {
            let reaped_at = state.reaped_at;
            state.uncertain.retain(|name, (entry, until)| {
                !(found.contains(name) || (reaped_at >= *until && listed.contains(&entry.app_id)))
            });
            for entry in &leftovers {
                let age = reaped_at.saturating_sub(entry.recorded_at as u64);
                if age > RECORD_LIFETIME_MS {
                    state.uncertain.remove(&entry.name);
                }
            }
        }
        for entry in &leftovers {
            let age = now_ms.saturating_sub(entry.recorded_at as u64);
            if found.contains(&entry.name) {
                continue;
            }
            if (age > RECORD_LIFETIME_MS && listed.contains(&entry.app_id))
                || age > RECORD_MAX_AGE_MS
            {
                self.forget_entry(&entry.name).await;
            }
        }
    }

    /// Finds recorded sessions by name, so a session whose id never arrived is found too.
    /// Stops the recorded sessions Expo lists as running under one app. `None` when the listing
    /// failed, which rules nothing out; otherwise the app and the names found.
    async fn stop_listed(
        &self,
        expo: &ExpoApi,
        app_id: &str,
        entries: &[LedgerEntry],
    ) -> Option<(String, Vec<String>)> {
        let active = expo.active_sessions(app_id).await.ok()?;
        let mut found = Vec::new();
        for entry in entries.iter().filter(|entry| entry.app_id == app_id) {
            let running: Vec<_> = active
                .iter()
                .filter(|session| session.name.as_deref() == Some(entry.name.as_str()))
                .collect();
            if running.is_empty() {
                continue;
            }
            found.push(entry.name.clone());
            for session in running {
                if self
                    .stop_session(expo, &session.id, &entry.name)
                    .await
                    .is_err()
                {
                    // Still running and billed: owned, counted, and retried by listing.
                    if let Ok(mut state) = self.state.lock() {
                        state
                            .unresolved
                            .insert(entry.name.clone(), session.id.clone());
                    }
                }
            }
        }
        Some((app_id.to_string(), found))
    }

    async fn stop_recorded(
        &self,
        expo: &ExpoApi,
        entries: &[LedgerEntry],
    ) -> (HashSet<String>, HashSet<String>) {
        let mut found: HashSet<String> = HashSet::new();
        let mut listed: HashSet<String> = HashSet::new();
        let mut app_ids: Vec<String> = Vec::new();
        for entry in entries {
            if !app_ids.contains(&entry.app_id) {
                app_ids.push(entry.app_id.clone());
            }
        }
        let listings: Vec<_> = app_ids
            .iter()
            .map(|app_id| self.stop_listed(expo, app_id, entries))
            .collect();
        let listings: Vec<_> = futures::stream::iter(listings)
            .buffer_unordered(STOP_CONCURRENCY)
            .collect()
            .await;
        for (app_id, names) in listings.into_iter().flatten() {
            listed.insert(app_id);
            found.extend(names);
        }
        (found, listed)
    }

    /**
     * Retries the stop of a session whose stop failed. A session Expo already
     * ended is let go even if stopping it keeps failing.
     */
    pub async fn retry_unresolved(&self, expo: &ExpoApi, name: &str, session_id: &str) {
        if self.stop_session(expo, session_id, name).await.is_err() {
            // Still running and billed, or unknown: keep it for the next retry.
            let Ok(current) = expo.session(session_id).await else {
                return;
            };
            if current.status != "STOPPED" && current.status != "ERRORED" {
                return;
            }
            self.forget_entry(name).await;
        }
        if let Ok(mut state) = self.state.lock() {
            state.unresolved.remove(name);
        }
    }

    pub async fn await_running(
        &self,
        expo: &ExpoApi,
        session_id: &str,
    ) -> Result<EasSessionEndpoints, BoxError> {
        let failed = |reason: &str, cause: String| DeviceBootError {
            host_id: self.config.id.clone(),
            device_id: session_id.to_string(),
            reason: reason.to_string(),
            cause: Defect::new("Error", cause),
        };
        let poll = async {
            loop {
                let session = retry_transient(|| expo.session(session_id)).await;
                let session = session.map_err(|error| {
                    self.unavailable(error.message(), Some(Defect::from(&error)))
                })?;
                if session.status == "STOPPED" || session.status == "ERRORED" {
                    let status = session.status;
                    let cause =
                        format!("Expo Simulators session ended ({status}) before it was ready");
                    return Err(Box::new(failed("launch_failed", cause)) as BoxError);
                }
                if session.status == "IN_PROGRESS"
                    && let Some(endpoints) = session.endpoints
                {
                    return Ok(endpoints);
                }
                tokio::time::sleep(POLL_INTERVAL).await;
            }
        };
        tokio::time::timeout(START_TIMEOUT, poll)
            .await
            .unwrap_or_else(|_| {
                let cause = "Expo Simulators session did not start in time".to_string();
                Err(Box::new(failed("timeout", cause)))
            })
    }

    pub fn catalog(&self) -> Vec<HostDevice> {
        catalog_devices()
    }
}

async fn retry_transient<F, Fut, T>(mut operation: F) -> Result<T, ExpoApiError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, ExpoApiError>>,
{
    let mut attempts = 0;
    loop {
        match operation().await {
            Ok(value) => return Ok(value),
            Err(error) => {
                attempts += 1;
                if attempts > TRANSIENT_RETRY_TIMES {
                    return Err(error);
                }
                tokio::time::sleep(TRANSIENT_RETRY_SPACING).await;
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;

    // TS ledger/shape branches (part 1): decode, catalog, path segments
    #[test]
    fn ledger_round_trips_and_tolerates_missing_refused() {
        let entries = vec![
            LedgerEntry {
                name: "eas-1".to_string(),
                app_id: "app-1".to_string(),
                recorded_at: 1_700_000_000_000.0,
                refused: None,
            },
            LedgerEntry {
                name: "eas-2".to_string(),
                app_id: "app-2".to_string(),
                recorded_at: 1_700_000_100_000.0,
                refused: Some(true),
            },
        ];
        let encoded = encode_ledger(&entries);
        assert_eq!(decode_ledger(&encoded).expect("decoded"), entries);
        assert_eq!(decode_ledger("[]").expect("empty"), Vec::new());
        assert!(decode_ledger("oops").is_err());
    }

    #[test]
    fn catalog_has_one_cloud_entry_per_platform() {
        let devices = catalog_devices();
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[0].id, "eas-ios");
        assert_eq!(devices[0].name, "iPhone (Expo Simulator)");
        assert_eq!(devices[0].version, "Cloud");
        assert!(!devices[0].booted);
        assert_eq!(devices[1].id, "eas-android");
        assert_eq!(devices[1].name, "Android (Expo Simulator)");
        assert_eq!(platform_spec(DevicePlatform::Ios).protocol, "serve-sim");
        assert_eq!(platform_spec(DevicePlatform::Ios).preview_prefix, "");
        assert_eq!(
            platform_spec(DevicePlatform::Android).hub_prefix,
            "/vendor/serve-emu"
        );
    }

    #[test]
    fn serve_api_decoders_require_non_empty_ids() {
        assert_eq!(
            decode_serve_sim_api(&serde_json::json!({ "device": "udid-1" })).as_deref(),
            Some("udid-1")
        );
        assert_eq!(
            decode_serve_sim_api(&serde_json::json!({ "device": "" })),
            None
        );
        assert_eq!(decode_serve_sim_api(&serde_json::json!({})), None);
        assert_eq!(
            decode_serve_emu_api(&serde_json::json!({ "serial": "emu-1" })).as_deref(),
            Some("emu-1")
        );
        assert_eq!(
            decode_serve_emu_api(&serde_json::json!({ "serial": "" })),
            None
        );
    }

    #[test]
    fn path_segments_decode_or_fail() {
        assert_eq!(
            decode_path_segment("hello%20world").as_deref(),
            Some("hello world")
        );
        assert_eq!(decode_path_segment("plain"), Some("plain".to_string()));
        assert_eq!(decode_path_segment("%zz"), None);
        assert_eq!(decode_path_segment("%"), None);
    }

    #[test]
    fn timing_constants_match_the_ts_source() {
        assert_eq!(POLL_INTERVAL, Duration::from_secs(5));
        assert_eq!(STATUS_TTL_MS, 15_000);
        assert_eq!(START_TIMEOUT, Duration::from_secs(900));
        assert_eq!(PREVIEW_TIMEOUT, Duration::from_secs(20));
        assert_eq!(REAP_INTERVAL_MS, 60_000);
        assert_eq!(RECORD_LIFETIME_MS, 10_800_000);
        assert_eq!(RECORD_MAX_AGE_MS, 86_400_000);
        assert_eq!(UNCERTAIN_CREATE_MS, 300_000);
        assert_eq!(TRANSIENT_RETRY_TIMES, 3);
        assert_eq!(TRANSIENT_RETRY_SPACING, Duration::from_secs(2));
    }

    #[test]
    fn missing_ledger_is_empty_and_unreadable_is_an_error() {
        let directory = tempfile::tempdir().expect("tempdir");
        let host = EasDeviceHost::make(
            EasDeviceHostConfig {
                id: "eas-1".to_string(),
                label: "Expo Simulators".to_string(),
                app_id: None,
                max_session_minutes: 30,
                idle_minutes: 10,
                max_concurrent_sessions: 2,
            },
            directory.path().to_string_lossy().into_owned(),
            std::sync::Arc::new(|_| {
                Box::pin(async {
                    Err(std::sync::Arc::new(std::io::Error::other("no http"))
                        as crate::device::expo_api::BoxError)
                })
            }),
            std::sync::Arc::new(|| Box::pin(async { Err(Defect::new("Error", "no credential")) })),
        );
        assert_eq!(host.read_ledger().expect("empty"), Vec::new());
        assert!(host.ledger_path().contains("eas-1.json"));
        let ledger_dir = std::path::Path::new(&host.ledger_path())
            .parent()
            .expect("parent")
            .to_path_buf();
        std::fs::create_dir_all(&ledger_dir).expect("mkdir");
        std::fs::write(host.ledger_path(), "oops").expect("write");
        let error = host.read_ledger().expect_err("unreadable");
        assert!(
            error.reason.contains("could not be read"),
            "{}",
            error.reason
        );
    }
}
