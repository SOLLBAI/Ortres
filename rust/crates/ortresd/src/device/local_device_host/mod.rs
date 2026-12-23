#![allow(dead_code)]

//! Port of `apps/server/src/device/LocalDeviceHost.ts` lines 1–450: constants, state files, the
//! Android SDK probe and the hub's environment. `make` is in `scope`.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError, Weak};

use futures::future::BoxFuture;
use ortres_shared::js_text::js_trim;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use tokio::task::JoinSet;

use crate::device::device_host::AgentDeviceEndpoint;
use crate::device::eas_device_host::DevicePlatform;
use crate::process_runner::ChildProcessHandle;

pub const HUB_READY_TIMEOUT_MS: u64 = 30_000;
pub const HUB_TOKEN_PATTERN: &str = r"(?-u:\b)token=([0-9A-Za-z_.~-]+)";
pub const DAEMON_READY_TIMEOUT_MS: u64 = 30_000;
pub const DAEMON_POLL_MS: u64 = 100;
pub const HUB_RESTART_STABLE_UPTIME_MS: u64 = 60_000;
pub const HUB_RESTART_MAX_DELAY_MS: u64 = 30_000;

/// `Schema.optional`: the key may be missing but not `null`.
pub(crate) fn not_null<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    deserializer: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(deserializer).map(Some)
}

/// Persisted so restarts without finalizers can clean up orphaned loopback listeners.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HubStateFile {
    pub pid: i64,
    pub port: i64,
    pub entry_path: String,
}

pub fn decode_hub_state_file(contents: &str) -> Result<HubStateFile, serde_json::Error> {
    serde_json::from_str(contents)
}

pub fn encode_hub_state_file(state: &HubStateFile) -> Result<String, serde_json::Error> {
    serde_json::to_string(state)
}

/// No `Debug`: it holds the daemon's token.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentDeviceDaemonFile {
    pub http_port: i64,
    pub token: String,
    #[serde(default, deserialize_with = "not_null")]
    pub pid: Option<i64>,
    #[serde(default, deserialize_with = "not_null")]
    pub version: Option<String>,
}

pub fn decode_daemon_file(contents: &str) -> Result<AgentDeviceDaemonFile, serde_json::Error> {
    serde_json::from_str(contents)
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct AgentDeviceFailureInspection {
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct AgentDeviceFailureDetails {
    pub reason: String,
    #[serde(default, deserialize_with = "not_null")]
    pub inspection: Option<AgentDeviceFailureInspection>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct AgentDeviceFailureError {
    pub details: AgentDeviceFailureDetails,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct AgentDeviceFailure {
    pub error: AgentDeviceFailureError,
}

pub fn decode_agent_device_failure(contents: &str) -> Option<AgentDeviceFailure> {
    serde_json::from_str(contents).ok()
}

/// The hub's `child` and `scope`: dropping the last clone, or closing it, ends the process.
#[derive(Clone)]
pub struct HubChild {
    pub pid: Option<u32>,
    open: Arc<Mutex<Option<OpenHubChild>>>,
}

struct OpenHubChild {
    child: Arc<dyn ChildProcessHandle>,
    /// `observeHubOutput`, which ends with the scope.
    _observer: JoinSet<()>,
}

impl HubChild {
    pub fn new(child: Arc<dyn ChildProcessHandle>, observer: JoinSet<()>) -> Self {
        Self {
            pid: child.pid(),
            open: Arc::new(Mutex::new(Some(OpenHubChild {
                child,
                _observer: observer,
            }))),
        }
    }

    pub fn is_running(&self) -> bool {
        self.open
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .is_some_and(|open| open.child.is_running())
    }

    /// Ends the process and waits for its exit.
    pub async fn close(&self) {
        let open = self
            .open
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take();
        if let Some(open) = open {
            let exited = open.child.exit_code();
            drop(open);
            let _ = exited.await;
        }
    }

    /// Ends when the process does, without keeping it running.
    pub fn exited(&self) -> BoxFuture<'static, ()> {
        let exited = self
            .open
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .map(|open| open.child.exit_code());
        Box::pin(async move {
            if let Some(exited) = exited {
                let _ = exited.await;
            }
        })
    }

    pub fn downgrade(&self) -> HubChildRef {
        HubChildRef {
            pid: self.pid,
            open: Arc::downgrade(&self.open),
        }
    }
}

/// Names a hub's process without keeping it running.
pub struct HubChildRef {
    pub pid: Option<u32>,
    open: Weak<Mutex<Option<OpenHubChild>>>,
}

impl HubChildRef {
    pub fn is(&self, child: &HubChild) -> bool {
        std::ptr::eq(self.open.as_ptr(), Arc::as_ptr(&child.open))
    }
}

/// `HubProcess`.
#[derive(Clone)]
pub struct HubProcess {
    pub node_path: String,
    pub child: HubChild,
    pub origin: String,
    pub token: String,
    pub started_at_millis: i64,
    pub emulator_extra_args: Option<String>,
    pub emulator_stamp: Option<String>,
}

/// `RunningHost`.
#[derive(Clone)]
pub struct RunningHost {
    pub hub: HubProcess,
    pub agent_device: Option<AgentDeviceEndpoint>,
    /// `DeviceHostReady["helpers"]`.
    pub helpers: Value,
}

/// The file system calls of the SDK probe.
pub struct SdkFileSystem<'a> {
    pub exists: &'a dyn Fn(&str) -> bool,
    pub real_path: &'a dyn Fn(&str) -> Option<String>,
}

/// `AndroidSdk`, what `androidSdk` found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AndroidSdk {
    pub root: Option<String>,
    pub adb: bool,
    pub emulator: bool,
    pub avdmanager: bool,
    pub legacy_avdmanager: bool,
}

fn separator(windows: bool) -> char {
    if windows { '\\' } else { '/' }
}

/// `path.join` for the host's platform, without resolving `.` and `..`.
fn join(windows: bool, parts: &[&str]) -> String {
    let sep = separator(windows);
    let joined = parts
        .iter()
        .filter(|part| !part.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join(&sep.to_string());
    let mut out = String::with_capacity(joined.len());
    for c in joined.chars() {
        let c = if windows && c == '/' { sep } else { c };
        // A Windows share keeps its two leading separators.
        if c == sep && out.ends_with(sep) && !(windows && out.len() == 1) {
            continue;
        }
        out.push(c);
    }
    out
}

fn dirname(windows: bool, path: &str) -> &str {
    let is_sep = |c: char| c == '/' || (windows && c == '\\');
    match path.trim_end_matches(is_sep).rfind(is_sep) {
        Some(0) => &path[..1],
        Some(index) => &path[..index],
        None => ".",
    }
}

pub fn android_sdk(
    environment: &HashMap<String, String>,
    platform: &str,
    fs: &SdkFileSystem<'_>,
) -> AndroidSdk {
    let windows = platform == "win32";
    let get = |name: &str| environment.get(name).map(String::as_str);
    let home = get("HOME").or_else(|| get("USERPROFILE")).unwrap_or("");
    let explicit: Vec<&str> = [get("ANDROID_HOME"), get("ANDROID_SDK_ROOT")]
        .into_iter()
        .flatten()
        .map(js_trim)
        .filter(|root| !root.is_empty())
        .collect();
    let adb_binary = if windows { "adb.exe" } else { "adb" };
    let avdmanager_binary = if windows {
        "avdmanager.bat"
    } else {
        "avdmanager"
    };
    let emulator_binary = if windows { "emulator.exe" } else { "emulator" };
    let inspect = |root: &str| {
        let exists = |parts: &[&str]| (fs.exists)(&join(windows, parts));
        let adb = exists(&[root, "platform-tools", adb_binary]);
        let emulator = exists(&[root, "emulator", emulator_binary]);
        let avdmanager = exists(&[root, "cmdline-tools", "latest", "bin", avdmanager_binary]);
        let legacy_avdmanager = !avdmanager && exists(&[root, "tools", "bin", avdmanager_binary]);
        AndroidSdk {
            root: Some(root.to_string()),
            adb,
            emulator,
            avdmanager,
            legacy_avdmanager,
        }
    };
    let local_app_data = get("LOCALAPPDATA").map_or_else(
        || join(windows, &[home, "AppData", "Local"]),
        str::to_string,
    );
    let candidates = explicit.iter().map(|root| (*root).to_string()).chain([
        join(windows, &[home, "Library", "Android", "sdk"]),
        join(windows, &[home, "Android", "Sdk"]),
        join(windows, &[&local_app_data, "Android", "Sdk"]),
    ]);
    for root in candidates {
        let sdk = inspect(&root);
        if sdk.adb || sdk.emulator {
            return sdk;
        }
    }
    // PATH entries can be slow to stat (network shares), so only consult them after the standard
    // locations miss.
    let search_path = get("PATH").or_else(|| get("Path")).unwrap_or("");
    for directory in search_path.split(if windows { ';' } else { ':' }) {
        if directory.is_empty() {
            continue;
        }
        let adb = join(windows, &[directory, adb_binary]);
        if !(fs.exists)(&adb) {
            continue;
        }
        let resolved = (fs.real_path)(&adb).unwrap_or(adb);
        let sdk = inspect(dirname(windows, dirname(windows, &resolved)));
        if sdk.adb || sdk.emulator {
            return sdk;
        }
    }
    // No real SDK anywhere: report what the configured root is missing.
    match explicit.first() {
        Some(root) => inspect(root),
        None => AndroidSdk::default(),
    }
}

pub fn platform_reason(
    platform: DevicePlatform,
    environment: &HashMap<String, String>,
    host_platform: &str,
    fs: &SdkFileSystem<'_>,
    is_command_available: &dyn Fn(&str) -> bool,
) -> Option<String> {
    if platform == DevicePlatform::Ios {
        if host_platform != "darwin" {
            return Some("iOS Simulators need macOS with Xcode.".to_string());
        }
        if !is_command_available("xcrun") {
            return Some("Xcode command line tools were not found.".to_string());
        }
        return None;
    }
    let sdk = android_sdk(environment, host_platform, fs);
    let Some(root) = sdk.root.filter(|root| !root.is_empty()) else {
        return Some(
            "Android SDK was not found. Install it with Android Studio or set ANDROID_HOME to your SDK directory."
                .to_string(),
        );
    };
    if !sdk.adb {
        return Some(format!(
            "Android SDK Platform-Tools are missing from {root}. Install them in Android Studio's SDK Manager."
        ));
    }
    if !sdk.emulator {
        return Some(format!(
            "Android Emulator is missing from {root}. Install it in Android Studio's SDK Manager."
        ));
    }
    if !sdk.avdmanager {
        if sdk.legacy_avdmanager {
            return Some(format!(
                "The Android SDK command-line tools in {root} appear to be an older, unsupported version. Install Android SDK Command-line Tools (latest) in Android Studio's SDK Manager under SDK Tools."
            ));
        }
        return Some(format!(
            "Android SDK Command-line Tools (latest) are missing from {root}. Install them in Android Studio's SDK Manager."
        ));
    }
    None
}

pub fn device_host_environment(
    environment: &HashMap<String, String>,
    sdk_root: Option<&str>,
    host_platform: &str,
) -> HashMap<String, String> {
    let mut env = environment.clone();
    let Some(sdk_root) = sdk_root.filter(|root| !root.is_empty()) else {
        return env;
    };
    let windows = host_platform == "win32";
    let rest = environment
        .get("PATH")
        .or_else(|| environment.get("Path"))
        .map_or("", String::as_str);
    let path = [
        join(windows, &[sdk_root, "platform-tools"]),
        join(windows, &[sdk_root, "emulator"]),
        rest.to_string(),
    ]
    .join(if windows { ";" } else { ":" });
    env.insert("ANDROID_HOME".to_string(), sdk_root.to_string());
    env.insert("PATH".to_string(), path);
    env
}

/// What `emulator -help-camera-*` answered.
pub struct EmulatorHelp {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

fn has_word(pattern: &str, text: &str) -> bool {
    regex::Regex::new(pattern).is_ok_and(|pattern| pattern.is_match(text))
}

/// `run_help` runs the emulator with one argument and a 5 s limit; `runtime_dir_is_owned` tells
/// whether a path is a directory owned by that user.
pub async fn hub_environment<F, Fut>(
    environment: &HashMap<String, String>,
    platform: &str,
    uid: Option<u32>,
    run_help: F,
    runtime_dir_is_owned: &(dyn Fn(&str, u32) -> bool + Sync),
) -> HashMap<String, String>
where
    F: Fn(String, String, HashMap<String, String>) -> Fut,
    Fut: Future<Output = Option<EmulatorHelp>>,
{
    let mut env = environment.clone();
    env.insert("FORCE_COLOR".to_string(), "0".to_string());
    env.insert("NO_COLOR".to_string(), "1".to_string());
    if let Some(android_home) = env.get("ANDROID_HOME").filter(|home| !home.is_empty()) {
        let windows = platform == "win32";
        let emulator = join(
            windows,
            &[
                android_home,
                "emulator",
                if windows { "emulator.exe" } else { "emulator" },
            ],
        );
        let mut overrides = Vec::new();
        for facing in ["front", "back"] {
            let argument = format!("-help-camera-{facing}");
            if let Some(result) = run_help(emulator.clone(), argument, env.clone()).await {
                let help = format!("{}\n{}", result.stdout, result.stderr);
                // The hub wires imagefile cameras unconditionally; older SDK emulators reject that
                // mode.
                if result.code == 0
                    && has_word(r"(?-u:\b)emulated(?-u:\b)", &help)
                    && !has_word(r"(?-u:\b)imagefile(?-u:\b)", &help)
                {
                    overrides.push(format!("-camera-{facing} emulated"));
                }
            }
        }
        if !overrides.is_empty() {
            let mut joined = overrides.join(" ");
            if let Some(extra) = env
                .get("EXPO_DEVICE_HUB_EMULATOR_EXTRA_ARGS")
                .filter(|extra| !extra.is_empty())
            {
                joined = format!("{joined} {extra}");
            }
            env.insert("EXPO_DEVICE_HUB_EMULATOR_EXTRA_ARGS".to_string(), joined);
        }
    }
    if platform == "linux"
        && !env.contains_key("XDG_RUNTIME_DIR")
        && let Some(uid) = uid
    {
        // SSH sessions may omit the directory where the emulator publishes its gRPC token.
        let runtime_dir = format!("/run/user/{uid}");
        if runtime_dir_is_owned(&runtime_dir, uid) {
            env.insert("XDG_RUNTIME_DIR".to_string(), runtime_dir);
        }
    }
    env
}

/// Only a Mac can list Apple simulators; elsewhere the hub's attempt surfaces as an error.
pub fn hub_platform_arguments(host_platform: &str) -> &'static [&'static str] {
    if host_platform == "darwin" {
        &[]
    } else {
        &["--platform", "android"]
    }
}

pub mod scope;
#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    fn map(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect()
    }

    fn diagnose(files: &[String], environment: &[(&str, &str)]) -> Option<String> {
        let fs = SdkFileSystem {
            exists: &|file| files.iter().any(|known| known == file),
            real_path: &|_| None,
        };
        platform_reason(
            DevicePlatform::Android,
            &map(environment),
            "darwin",
            &fs,
            &|_| false,
        )
    }

    fn files(root: &str, names: &[&str]) -> Vec<String> {
        names.iter().map(|name| format!("{root}/{name}")).collect()
    }

    const COMPLETE: [&str; 3] = [
        "platform-tools/adb",
        "emulator/emulator",
        "cmdline-tools/latest/bin/avdmanager",
    ];

    #[test]
    fn uses_the_standard_windows_sdk_without_probing_path() {
        let root = "C:\\Users\\test\\AppData\\Local\\Android\\Sdk";
        let probes = RefCell::new(Vec::<String>::new());
        let adb = format!("{root}\\platform-tools\\adb.exe");
        let fs = SdkFileSystem {
            exists: &|file| {
                probes.borrow_mut().push(file.to_string());
                file == adb
            },
            real_path: &|_| panic!("Standard SDK must not resolve PATH executables"),
        };
        let environment = map(&[
            ("USERPROFILE", "C:\\Users\\test"),
            ("LOCALAPPDATA", "C:\\Users\\test\\AppData\\Local"),
            ("PATH", "\\\\slow-share\\tools;C:\\other-tools"),
        ]);
        let sdk = android_sdk(&environment, "win32", &fs);
        assert_eq!(sdk.root.as_deref(), Some(root));
        assert!(sdk.adb);
        assert!(
            probes
                .borrow()
                .iter()
                .all(|file| file.starts_with("C:\\Users\\test\\"))
        );
    }

    #[test]
    fn falls_back_to_adb_on_the_windows_path() {
        let root = "D:\\Android\\Sdk";
        let resolved = RefCell::new(Vec::<String>::new());
        let adb = format!("{root}\\platform-tools\\adb.exe");
        let fs = SdkFileSystem {
            exists: &|file| file == "C:\\shims\\adb.exe" || file == adb,
            real_path: &|file| {
                resolved.borrow_mut().push(file.to_string());
                Some(adb.clone())
            },
        };
        let environment = map(&[
            ("USERPROFILE", "C:\\Users\\test"),
            ("Path", "C:\\missing;C:\\shims"),
        ]);
        let sdk = android_sdk(&environment, "win32", &fs);
        assert_eq!(sdk.root.as_deref(), Some(root));
        assert!(sdk.adb);
        assert_eq!(*resolved.borrow(), ["C:\\shims\\adb.exe"]);
    }

    #[test]
    fn explains_how_to_upgrade_legacy_command_line_tools() {
        let root = "/test/home/Library/Android/sdk";
        let present = files(
            root,
            &[
                "platform-tools/adb",
                "emulator/emulator",
                "tools/bin/avdmanager",
            ],
        );
        let reason = diagnose(&present, &[("HOME", "/test/home")]).unwrap();
        assert!(reason.contains("older, unsupported version"));
        assert!(reason.contains(root));
        assert!(reason.contains(
            "Install Android SDK Command-line Tools (latest) in Android Studio's SDK Manager under SDK Tools."
        ));
    }

    #[test]
    fn accepts_the_latest_tools_beside_legacy_ones() {
        let mut present = files("/sdk", &COMPLETE);
        present.push("/sdk/tools/bin/avdmanager".to_string());
        assert_eq!(diagnose(&present, &[("ANDROID_HOME", "/sdk")]), None);
    }

    #[test]
    fn falls_back_past_an_android_home_that_is_not_an_sdk() {
        let complete = files("/parent/sdk", &COMPLETE);
        for environment in [
            [
                ("ANDROID_HOME", "/parent"),
                ("ANDROID_SDK_ROOT", "/parent/sdk"),
            ],
            [
                ("ANDROID_HOME", "/parent"),
                ("PATH", "/parent/sdk/platform-tools"),
            ],
        ] {
            assert_eq!(diagnose(&complete, &environment), None);
        }
    }

    #[test]
    fn discovers_the_standard_macos_sdk() {
        let present = files("/test/home/Library/Android/sdk", &COMPLETE);
        assert_eq!(diagnose(&present, &[("HOME", "/test/home")]), None);
    }

    #[test]
    fn reports_both_platforms_available() {
        let present = files("/base/sdk", &COMPLETE);
        let fs = SdkFileSystem {
            exists: &|file| present.iter().any(|known| known == file),
            real_path: &|_| None,
        };
        let environment = map(&[("HOME", "/base"), ("ANDROID_HOME", "/base/sdk")]);
        for platform in [DevicePlatform::Ios, DevicePlatform::Android] {
            let reason = platform_reason(platform, &environment, "darwin", &fs, &|name| {
                name == "xcrun"
            });
            assert_eq!(reason, None);
        }
    }

    #[tokio::test]
    async fn recovers_an_owned_runtime_directory_without_overriding_explicit_ones() {
        let recovered = Some("/run/user/1000");
        let custom = Some("/custom/runtime");
        // (platform, uid, XDG_RUNTIME_DIR, is a directory, its owner, expected)
        let cases = [
            ("linux", Some(1000), None, true, 1000, recovered),
            ("linux", Some(1000), custom, true, 1000, custom),
            ("linux", Some(1000), Some(""), true, 1000, Some("")),
            ("linux", Some(1000), None, true, 1001, None),
            ("linux", Some(1000), None, false, 1000, None),
            ("linux", None, None, true, 1000, None),
            ("darwin", Some(1000), None, true, 1000, None),
            ("win32", Some(1000), None, true, 1000, None),
        ];
        for (platform, uid, runtime_dir, is_directory, owner, expected) in cases {
            let mut environment = map(&[("PATH", "/usr/bin")]);
            if let Some(runtime_dir) = runtime_dir {
                environment.insert("XDG_RUNTIME_DIR".to_string(), runtime_dir.to_string());
            }
            let is_owned = |path: &str, uid: u32| {
                assert_eq!(path, "/run/user/1000");
                is_directory && owner == uid
            };
            let no_help = |_, _, _| async { None };
            let env = hub_environment(&environment, platform, uid, no_help, &is_owned).await;
            assert_eq!(env.get("XDG_RUNTIME_DIR").map(String::as_str), expected);
            assert_eq!(env["PATH"], "/usr/bin");
            assert_eq!(env["FORCE_COLOR"], "0");
            assert_eq!(env["NO_COLOR"], "1");
        }
        let no_help = |_, _, _| async { None };
        let missing =
            hub_environment(&HashMap::new(), "linux", Some(1000), no_help, &|_, _| false).await;
        assert!(!missing.contains_key("XDG_RUNTIME_DIR"));
    }

    #[tokio::test]
    async fn configures_supported_emulator_cameras() {
        let both = "-camera-front emulated -camera-back emulated";
        let with_extra =
            "-camera-front emulated -camera-back emulated -memory 4096 -camera-front none";
        let imagefile = "emulated imagefile:<path> none";
        let cases = [
            (
                "emulated webcam<N> none",
                "emulated virtualscene none",
                0,
                None,
                Some(both),
            ),
            (imagefile, imagefile, 0, None, None),
            (
                "emulated none",
                "emulated none",
                0,
                Some("-memory 4096 -camera-front none"),
                Some(with_extra),
            ),
            (
                "emulated none",
                imagefile,
                0,
                None,
                Some("-camera-front emulated"),
            ),
            ("emulated none", "emulated none", 1, None, None),
        ];
        for (front, back, code, extra, expected) in cases {
            let run = |command: String, argument: String, _: HashMap<String, String>| async move {
                assert_eq!(command, "/sdk/emulator/emulator");
                assert!(argument == "-help-camera-front" || argument == "-help-camera-back");
                Some(EmulatorHelp {
                    code,
                    stdout: if argument == "-help-camera-front" {
                        front.to_string()
                    } else {
                        back.to_string()
                    },
                    stderr: String::new(),
                })
            };
            let mut environment = map(&[("ANDROID_HOME", "/sdk")]);
            if let Some(extra) = extra {
                environment.insert(
                    "EXPO_DEVICE_HUB_EMULATOR_EXTRA_ARGS".to_string(),
                    extra.to_string(),
                );
            }
            let env = hub_environment(&environment, "darwin", Some(1000), run, &|_, _| false).await;
            assert_eq!(
                env.get("EXPO_DEVICE_HUB_EMULATOR_EXTRA_ARGS")
                    .map(String::as_str),
                expected
            );
        }
    }
}
