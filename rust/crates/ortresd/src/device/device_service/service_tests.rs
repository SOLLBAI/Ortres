//! The cases of `apps/server/src/device/DeviceService.test.ts` on `makeWithHosts`, in its order.
//! Those on the live service are in `make_tests.rs`.
//!
//! The hub operations time out on Tokio's clock, which no test can move here. So a hub that does
//! not answer a listing answers as after its 40 seconds, and a slow shutdown waits for the test.

use std::collections::{BTreeSet, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures::future::{BoxFuture, FutureExt as _, ready};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::closing::DeviceServiceWithHosts;
use super::make::install_error_value;
use super::test_hosts::{
    AVD, Commands, EMULATOR, Fake, Gate, Options, agent_ready, answer, device, fixture,
    hub_operations, in_time, minimal_png, output, ready_host, service_on, settings_input,
    steady_host, summary,
};
use super::{
    AgentDeviceLaunchers, Answer, BoxError, ConfigureAgent, DeviceError, DeviceService, LocateError,
};
use crate::device::agent_device_target::agent_device_session;
use crate::device::device_host::{
    AgentDeviceBinding, AgentDeviceStartError, DeviceHost, DeviceHostError, DeviceOperations,
};
use crate::device::device_hub_operations::{ANDROID_SHUTDOWN_TIMEOUT, HostDevice};
use crate::device::device_toolchain::ensure_device_hub;
use crate::device::local_device_host::scope::HttpClientFn;
use crate::device::ssh_device_host::SshWindowsHostError;
use crate::process_runner::{self, ChildProcessHandle, ChildProcessSpawner};

fn on() -> Value {
    json!({ "enableDeviceSupport": true })
}

async fn configure(service: &DeviceServiceWithHosts, input: Value) -> Value {
    service.configure(input).await.unwrap()
}

async fn enable(service: &DeviceServiceWithHosts) -> Value {
    configure(service, json!({ "enabled": true })).await
}

async fn enable_agents(service: &DeviceServiceWithHosts) {
    let input = json!({ "enabled": true, "agentAccessEnabled": true });
    configure(service, input).await;
}

async fn open(
    service: &DeviceServiceWithHosts,
    thread: &str,
    device: &str,
) -> Result<Value, DeviceError> {
    let input = json!({ "threadId": thread, "deviceId": device, "platform": "android" });
    service.open(input, None).await
}

async fn open_avd(service: &DeviceServiceWithHosts, thread: &str) -> Value {
    open(service, thread, AVD).await.unwrap()
}

fn list_of(value: &Value) -> &Vec<Value> {
    value.as_array().unwrap()
}

fn ids(state: &Value) -> Vec<&str> {
    let devices = list_of(&state["devices"]).iter();
    devices
        .map(|device| device["id"].as_str().unwrap())
        .collect()
}

fn sessions(service: &DeviceServiceWithHosts) -> Vec<Value> {
    list_of(&service.state()["sessions"]).clone()
}

fn booted(state: &Value, id: &str) -> Value {
    let mut devices = list_of(&state["devices"]).iter();
    devices.find(|device| device["id"] == id).unwrap()["booted"].clone()
}

fn phone(id: &str, booted: bool) -> Value {
    device(id, "iPhone", "ios", "26", booted)
}

fn path_of(url: &str) -> String {
    reqwest::Url::parse(url).unwrap().path().to_owned()
}

fn http(
    handler: impl Fn(String, Option<Value>) -> (u16, Value) + Send + Sync + 'static,
) -> HttpClientFn {
    Arc::new(move |request| {
        let (status, body) = handler(path_of(&request.url), request.body);
        Box::pin(async move { Ok(answer(status, &body)) })
    })
}

fn no_commands() -> Commands {
    Arc::new(|_, _| output(0, "", ""))
}

/// `DeviceService.test.ts:72`.
#[tokio::test]
async fn retries_a_hub_rejected_screenshot_with_simctl_only_on_ios_26_and_older() {
    in_time(async {
        for status in [400, 500] {
            let commands: Commands = Arc::new(|_, _| output(0, "iVBORw==", ""));
            let rejecting = http(move |_, _| (status, json!("private hub output")));
            let operations = hub_operations("local", rejecting, commands, |_| false);
            let screenshot = |version: &str| {
                let phone = HostDevice {
                    id: "phone".to_owned(),
                    name: "Phone".to_owned(),
                    version: version.to_owned(),
                    platform: "ios".to_owned(),
                    booted: true,
                    physical: false,
                };
                let operations = operations.clone();
                async move { operations.screenshot(&phone).await }
            };
            let error = screenshot("iOS 27.0").await.unwrap_err();
            let error = super::errors::device_error("screenshot", &error);
            assert_eq!(error.tag(), "DeviceOperationError");
            assert_eq!(error.0["reason"], "hub_rejected");
            assert_eq!(screenshot("iOS 26.3").await.unwrap(), [137, 80, 78, 71]);
        }
    })
    .await;
}

/// `DeviceService.test.ts:107`.
#[tokio::test]
async fn lists_adb_attached_physical_devices_when_the_hub_cannot_run_avdmanager() {
    in_time(async {
    let hub = http(|_, _| {
        let error = json!({
            "id": "avd",
            "message": "[android-utils] Failed to run `avdmanager list avd`:",
            "error": "Error: Command failed: avdmanager list avd\nThe operation couldn’t be completed. Unable to locate a Java Runtime.",
        });
        (200, json!({ "simulators": [], "emulators": [], "errors": [error] }))
    });
    let commands: Commands = Arc::new(|command, args| {
        let has = |arg: &str| command == "adb" && args.iter().any(|other| other == arg);
        if has("devices") {
            let devices = "List of devices attached\nR52T10ABCDE            device usb:1-1 product:gts9wifi model:SM_X710 device:gts9wifi transport_id:1\n\n";
            output(0, devices, "")
        } else if has("getprop") {
            let properties = "[ro.product.manufacturer]: [samsung]\n[ro.product.model]: [SM-X710]\n[ro.build.version.release]: [15]\n";
            output(0, properties, "")
        } else {
            output(0, "", "")
        }
    });
    let operations = hub_operations("local", hub, commands, |platform| platform == "android");
    let listed = operations.list().await.unwrap();
    let mut devices = list_of(&listed["devices"]).iter();
    let tablet = devices.find(|device| device["id"] == "R52T10ABCDE").unwrap();
    assert_eq!(tablet["platform"], "android");
    assert_eq!(tablet["booted"], true);
    assert_eq!(tablet["physical"], true);
    })
    .await;
}

fn failing(error: impl Fn() -> BoxError + Send + Sync + 'static) -> Options {
    Options {
        runtime_failure: Some(Arc::new(error)),
        ..Options::default()
    }
}

/// `DeviceService.test.ts:453`.
#[tokio::test]
async fn exposes_daemon_startup_diagnostics_through_agent_readiness_and_host_status() {
    in_time(async {
        let startup = AgentDeviceStartError {
            host_id: "local".to_owned(),
            state_dir: "/test/device/agent-device".to_owned(),
            exit_code: Some(1),
            reason: "daemon_lock_not_directory".to_owned(),
            cause: json!({ "stdout": "private startup diagnostics", "code": 1 }),
        };
        let message = startup.message();
        let failure = startup.clone();
        let (service, fake) = fixture(failing(move || Box::new(failure.clone()))).await;
        fake.enable(true);
        let error = service
            .agent_readiness_if_supported(None)
            .await
            .err()
            .unwrap();
        assert_eq!(error.tag(), "DeviceHostUnavailableError");
        assert_eq!(error.0["reason"], message);
        assert_eq!(
            error.0["cause"],
            json!({ "name": "AgentDeviceStartError", "message": message, "cause": startup.cause })
        );
        assert!(error.message().contains("daemon.lock is not a directory"));
        assert!(!error.message().contains("private startup diagnostics"));
        let status = json!({ "status": "failed", "detail": message });
        assert_eq!(service.state()["hostStatuses"]["local"], status);
    })
    .await;
}

struct NoNpm;

impl ChildProcessSpawner for NoNpm {
    fn spawn(
        &self,
        command: String,
        _args: Vec<String>,
        _cwd: Option<String>,
        _env: Option<std::collections::HashMap<String, String>>,
        _extend_env: bool,
        _shell: bool,
        _force_kill_after_ms: u64,
    ) -> BoxFuture<'static, Result<Arc<dyn ChildProcessHandle>, Value>> {
        let description = format!("spawn {command} ENOENT");
        let cause = json!({ "_tag": "NotFound", "description": description });
        Box::pin(async move { Err(cause) })
    }
}

/// `DeviceService.test.ts:483`.
#[tokio::test]
async fn names_the_missing_npm_in_the_host_status_when_device_support_cannot_install() {
    in_time(async {
        let directory = tempfile::tempdir().unwrap();
        let runner = process_runner::make(Arc::new(NoNpm), "linux", Default::default(), None);
        let base_dir = directory.path().to_string_lossy();
        let error = ensure_device_hub(&base_dir, &runner).await.unwrap_err();
        let failure = DeviceHostError {
            host_id: "local".to_owned(),
            step: "installing device support".to_owned(),
            cause: install_error_value(&error),
        };
        let (service, fake) = fixture(failing(move || Box::new(failure.clone()))).await;
        fake.enable(false);
        let state = service.list().await.unwrap();
        let detail = state["hostStatuses"]["local"]["detail"].as_str().unwrap();
        let has_word = |word: &str| detail.split([' ', ',']).any(|part| part == word);
        assert!(has_word("npm") && detail.contains("Node.js"), "{detail}");
    })
    .await;
}

/// `DeviceService.test.ts:522`.
#[tokio::test]
async fn reports_ssh_probe_failures_through_readiness_and_host_status() {
    in_time(async {
    const WINDOWS: &str = "Connected over SSH, but this host runs Windows, and SSH device hosts currently need macOS or Linux. To use this machine's devices, run Ortres on it and connect to that environment.";
    let private = "private diagnostics";
    let no_node = "private diagnostics\nNode is missing from the non-interactive SSH PATH";
    for (exit_code, stderr, expected) in [
        (1, private, WINDOWS),
        (9009, private, WINDOWS),
        (
            1,
            no_node,
            "Connected over SSH, but Node is not on this host's PATH for non-interactive SSH commands.",
        ),
    ] {
        let command = json!({
            "_tag": "SshCommandError",
            "command": ["ssh", "private arguments"],
            "exitCode": exit_code,
            "stderr": stderr,
            "message": private,
        });
        let failure = DeviceHostError {
            host_id: "local".to_owned(),
            step: "probe".to_owned(),
            cause: SshWindowsHostError { cause: command }.to_value(),
        };
        let message = failure.message();
        let (service, fake) = fixture(failing(move || Box::new(failure.clone()))).await;
        fake.enable(true);
        let readiness = service.readiness(None).await.err().unwrap();
        let first = service.state()["hostStatuses"]["local"].clone();
        let agents = service.agent_readiness_if_supported(None).await.err().unwrap();
        let second = service.state()["hostStatuses"]["local"].clone();
        for (error, status) in [(readiness, first), (agents, second)] {
            assert_eq!(error.0["reason"], expected);
            assert_eq!(error.0["cause"]["name"], "DeviceHostError");
            assert_eq!(error.0["cause"]["message"], message);
            assert_eq!(status, json!({ "status": "failed", "detail": expected }));
        }
    }
    })
    .await;
}

/// `DeviceService.test.ts:577`.
#[tokio::test]
async fn listing_and_provider_startup_do_not_start_helpers_before_consent() {
    in_time(async {
        let (service, fake) = fixture(Options::default()).await;
        assert_eq!(service.list().await.unwrap()["hostStatus"], "disabled");
        assert!(
            service
                .readiness_if_supported(None)
                .await
                .unwrap()
                .is_none()
        );
        assert!(service.readiness(None).await.is_err());
        assert!(fake.starts.lock().unwrap().is_empty());
        assert!(fake.requests.lock().unwrap().is_empty());
    })
    .await;
}

/// `DeviceService.test.ts:589`.
#[tokio::test]
async fn explicit_setup_discovers_never_booted_avds_and_disabling_stops_helpers() {
    in_time(async {
        let (service, fake) = fixture(Options::default()).await;
        let state = enable(&service).await;
        assert_eq!(fake.settings.lock().unwrap()["enableDeviceSupport"], true);
        assert_eq!(ids(&state), [AVD]);
        assert_eq!(booted(&state, AVD), false);
        assert_eq!(*fake.starts.lock().unwrap(), ["start"]);
        let disabled = configure(&service, json!({ "enabled": false })).await;
        assert_eq!(disabled["hostStatus"], "disabled");
        assert_eq!(disabled["devices"], json!([]));
        assert_eq!(fake.settings.lock().unwrap()["enableDeviceSupport"], false);
        assert!(
            service
                .readiness_if_supported(None)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(*fake.starts.lock().unwrap(), ["start", "stop"]);
    })
    .await;
}

/// `DeviceService.test.ts:609`.
#[tokio::test]
async fn boots_a_stopped_avd_and_uses_its_emulator_serial_without_duplicating_it() {
    in_time(async {
        let (service, fake) = fixture(Options::default()).await;
        enable(&service).await;
        assert_eq!(open_avd(&service, "thread-1").await["deviceId"], EMULATOR);
        assert_eq!(fake.requested("/boot"), 1);
        let state = service.state();
        assert_eq!(ids(&state), [EMULATOR]);
        assert_eq!(state["bootingDevices"], json!([]));
    })
    .await;
}

/// `DeviceService.test.ts:626`.
#[tokio::test]
async fn blocks_only_emulator_video_until_ffmpeg_is_usable_then_allows_retry() {
    in_time(async {
        let (service, fake) = fixture(Options::default()).await;
        let mut physical = device("physical-android", "Pixel", "android", "Android 15", true);
        physical["physical"] = json!(true);
        let simulator = device("ios-simulator", "iPhone", "ios", "iOS 18", true);
        fake.devices.lock().unwrap().extend([physical, simulator]);
        let encoder = |code, stdout: &str, stderr: &str| {
            *fake.encoder_result.lock().unwrap() = output(code, stdout, stderr);
        };
        encoder(127, "", "spawn ffmpeg ENOENT");
        let state = enable(&service).await;
        assert_eq!(ids(&state), ["ios-simulator", "physical-android", AVD]);
        let thread = "emulator-video-readiness";
        let physical = open(&service, thread, "physical-android").await.unwrap();
        let ios = json!({ "threadId": thread, "deviceId": "ios-simulator", "platform": "ios" });
        let ios = service.open(ios, None).await.unwrap();
        assert_eq!(physical["deviceId"], "physical-android");
        assert_eq!(ios["deviceId"], "ios-simulator");
        let opened = vec![physical, ios];
        let refused = |id: &'static str| {
            let service = service.clone();
            async move { open(&service, thread, id).await.unwrap_err().message() }
        };

        let missing = refused(AVD).await;
        assert!(
            missing.contains("ffmpeg") && missing.contains("emulator"),
            "{missing}"
        );
        assert_eq!(fake.requested("/boot"), 0);
        assert_eq!(sessions(&service), opened);
        let booting = service.state().get("bootingDevices").cloned();
        assert_eq!(booting.unwrap_or(json!([])), json!([]));

        encoder(1, "", "cannot execute ffmpeg");
        assert!(refused(AVD).await.contains("ffmpeg"));
        let rgb_only = " V....D libx264rgb   libx264 H.264 / AVC RGB (codec h264)";
        encoder(0, rgb_only, "");
        assert!(refused(AVD).await.contains("needs the libx264 encoder"));
        assert_eq!(fake.requested("/boot"), 0);
        assert_eq!(sessions(&service), opened);

        let running = device(
            "emulator-5556",
            "Already_booted",
            "android",
            "Android 15",
            true,
        );
        fake.devices.lock().unwrap().push(running);
        assert!(refused("emulator-5556").await.contains("libx264"));

        encoder(0, " V....D libx264", "");
        assert_eq!(open_avd(&service, thread).await["deviceId"], EMULATOR);
        assert_eq!(fake.requested("/boot"), 1);
    })
    .await;
}

#[tokio::test]
async fn only_a_server_without_node_asks_ffmpeg_itself() {
    in_time(async {
        for is_without_node in [false, true] {
            let options = Options {
                is_without_node,
                ..Options::default()
            };
            let (service, fake) = fixture(options).await;
            enable(&service).await;
            open_avd(&service, "thread").await;
            let asked = fake.encoder_commands.lock().unwrap().clone();
            let (command, first) = asked.last().unwrap();
            if is_without_node {
                assert_ne!(command, "node");
                assert_eq!(first, "-hide_banner");
            } else {
                assert_eq!((command.as_str(), first.as_str()), ("node", "-e"));
            }
        }
    })
    .await;
}

/// `DeviceService.test.ts:708`.
#[tokio::test]
async fn opens_emulators_on_hosts_that_route_their_own_streams_without_ffmpeg() {
    in_time(async {
        let options = Options {
            routes_streams: true,
            ..Options::default()
        };
        let (service, fake) = fixture(options).await;
        *fake.encoder_result.lock().unwrap() = output(127, "", "host commands unavailable");
        enable(&service).await;
        assert_eq!(
            open_avd(&service, "pool-emulator").await["deviceId"],
            EMULATOR
        );
        assert_eq!(fake.requested("/boot"), 1);
    })
    .await;
}

/// `DeviceService.test.ts:731`.
#[tokio::test]
async fn installs_agent_support_only_after_the_separate_agent_permission() {
    in_time(async {
        let (service, fake) = fixture(Options::default()).await;
        let agent_starts = || fake.agent_starts.load(Ordering::SeqCst);
        enable(&service).await;
        assert_eq!(agent_starts(), 0);
        assert!(
            service
                .agent_readiness_if_supported(None)
                .await
                .unwrap()
                .is_none()
        );

        configure(&service, json!({ "agentAccessEnabled": true })).await;
        assert_eq!(agent_starts(), 1);
        assert_eq!(
            fake.settings.lock().unwrap()["enableAgentDeviceAccess"],
            true
        );
        assert_eq!(service.state()["agentAccessEnabled"], true);

        let input = json!({ "agentAccessEnabled": false, "onboardingCompleted": true });
        configure(&service, input).await;
        assert_eq!(fake.agent_stops.load(Ordering::SeqCst), 1);
        assert_eq!(service.state()["onboardingCompleted"], true);
        assert_eq!(
            fake.settings.lock().unwrap()["deviceOnboardingCompleted"],
            true
        );
    })
    .await;
}

/// `DeviceService.test.ts:859`.
#[tokio::test]
async fn publishes_boot_progress_and_does_not_restore_sessions_after_support_is_disabled() {
    in_time(async {
        let gate = Arc::new(Gate::default());
        let booting = Arc::clone(&gate);
        let options = Options {
            on_boot: Some(Arc::new(move || {
                let gate = Arc::clone(&booting);
                async move { gate.pass().await }.boxed()
            })),
            ..Options::default()
        };
        let (service, _) = fixture(options).await;
        enable(&service).await;
        let opener = service.clone();
        let opening = tokio::spawn(async move { open(&opener, "thread-1", AVD).await });
        gate.entered.notified().await;
        let state = service.state();
        let names = list_of(&state["bootingDevices"]).iter();
        let names: Vec<&Value> = names.map(|device| &device["name"]).collect();
        assert_eq!(names, [AVD]);
        configure(&service, json!({ "enabled": false })).await;
        gate.proceed.notify_one();
        assert!(opening.await.unwrap().is_err());
        let state = service.state();
        assert_eq!(state["hostStatus"], "disabled");
        for key in ["devices", "sessions", "bootingDevices"] {
            assert_eq!(state[key], json!([]), "{key}");
        }
    })
    .await;
}

/// A caller that goes away does not leave its device booting.
#[tokio::test]
async fn an_abandoned_open_takes_its_device_off_the_booting_ones() {
    in_time(async {
        let gate = Arc::new(Gate::default());
        let booting = Arc::clone(&gate);
        let options = Options {
            on_boot: Some(Arc::new(move || {
                let gate = Arc::clone(&booting);
                async move { gate.pass().await }.boxed()
            })),
            ..Options::default()
        };
        let (service, _) = fixture(options).await;
        enable(&service).await;
        let opener = service.clone();
        let opening = tokio::spawn(async move { open(&opener, "thread-1", AVD).await });
        gate.entered.notified().await;
        assert_eq!(list_of(&service.state()["bootingDevices"]).len(), 1);
        opening.abort();
        assert!(opening.await.unwrap_err().is_cancelled());
        assert_eq!(service.state()["bootingDevices"], json!([]));
    })
    .await;
}

/// `DeviceService.test.ts:885`.
#[tokio::test]
async fn a_session_whose_device_is_no_longer_listed_ends_only_on_a_host_that_ends_devices() {
    in_time(async {
        for (ends_devices, kept) in [(true, 0), (false, 1)] {
            let options = Options {
                ends_devices,
                ..Options::default()
            };
            let (service, fake) = fixture(options).await;
            enable(&service).await;
            open_avd(&service, "ended-by-host").await;
            let opened = sessions(&service);
            assert_eq!(opened.len(), 1);
            assert_eq!(opened[0]["deviceId"], EMULATOR);
            fake.booted.store(false, Ordering::SeqCst);
            service.list().await.unwrap();
            assert_eq!(sessions(&service).len(), kept);
        }
    })
    .await;
}

/// `DeviceService.test.ts:916`.
#[tokio::test]
async fn captures_an_explicit_device_before_any_client_lists_devices() {
    in_time(async {
        let (service, fake) = fixture(Options::default()).await;
        fake.enable(false);
        assert_eq!(service.state()["devices"], json!([]));
        let capture = service.screenshot(None, AVD).await.unwrap();
        assert_eq!(capture.device["id"], AVD);
        assert_eq!(capture.png, minimal_png());
        assert!(fake.requested("/api/devices") > 0);
    })
    .await;
}

/// `DeviceService.test.ts:930`.
#[tokio::test]
async fn drops_text_that_adb_prints_around_the_png() {
    in_time(async {
        let (service, fake) = fixture(Options::default()).await;
        fake.enable(false);
        let warning = b"[Warning] Multiple displays were found\n".to_vec();
        *fake.screenshot_body.lock().unwrap() = [warning, minimal_png(), vec![10]].concat();
        let capture = service.screenshot(None, AVD).await.unwrap();
        assert_eq!(capture.png, minimal_png());
    })
    .await;
}

/// `DeviceService.test.ts:941`.
#[tokio::test]
async fn fails_instead_of_returning_bytes_that_hold_no_complete_png() {
    in_time(async {
        let (service, fake) = fixture(Options::default()).await;
        fake.enable(false);
        *fake.screenshot_body.lock().unwrap() = minimal_png()[..30].to_vec();
        let error = service.screenshot(None, AVD).await.err().unwrap();
        assert_eq!(error.tag(), "DeviceOperationError");
        assert_eq!(error.0["reason"], "hub_rejected");
    })
    .await;
}

/// `DeviceService.test.ts:957`.
#[tokio::test]
async fn keeps_other_discovery_warnings_and_clears_them_when_only_a_deleted_plist_remains() {
    in_time(async {
    let (service, fake) = fixture(Options::default()).await;
    let missing = json!({
        "message": "[apple-utils] Failed to read CoreSimulator plist at /Users/test/Library/Developer/CoreSimulator/Devices/deleted-simulator/device.plist:",
        "error": "Error: ENOENT: no such file or directory",
    });
    let warnings = json!([missing, { "message": "Android discovery failed." }]);
    *fake.discovery_errors.lock().unwrap() = warnings;
    let initial = enable(&service).await;
    assert_eq!(initial["hostStatusDetail"], "Android discovery failed.");
    *fake.discovery_errors.lock().unwrap() = json!([missing]);
    let refreshed = service.list().await.unwrap();
    assert_eq!(refreshed.get("hostStatusDetail"), None);
    assert_eq!(refreshed["hostStatuses"]["local"].get("detail"), None);
    })
    .await;
}

/// `DeviceService.test.ts:974`.
#[tokio::test]
async fn hides_android_discovery_failures_when_the_host_has_no_android_sdk() {
    in_time(async {
        let (service, fake) = fixture(Options::default()).await;
        let avdmanager = "[android-utils] Failed to run `avdmanager list avd`:";
        *fake.discovery_errors.lock().unwrap() =
            json!([{ "message": avdmanager }, { "message": "iOS discovery failed." }]);
        fake.android_available.store(false, Ordering::SeqCst);
        let without_sdk = enable(&service).await;
        assert_eq!(without_sdk["hostStatusDetail"], "iOS discovery failed.");
        fake.android_available.store(true, Ordering::SeqCst);
        let with_sdk = service.list().await.unwrap();
        let both = format!("{avdmanager}\niOS discovery failed.");
        assert_eq!(with_sdk["hostStatusDetail"], both);
    })
    .await;
}

const SIMCTL: &str = "[apple-utils] Failed to run `xcrun simctl list devices --json`:";

/// `DeviceService.test.ts:1020`.
#[tokio::test]
async fn keeps_the_cause_from_the_hubs_error_in_discovery_warnings_without_the_stack() {
    in_time(async {
    let cause = "An error was encountered processing the command (domain=NSPOSIXErrorDomain, code=60): Unable to connect to CoreSimulatorService [xcrun shim fail mode]";
    let simctl_error = format!(
        "Error: Command failed: xcrun simctl list devices --json
{cause}

    at genericNodeError (node:internal/errors:986:15)
    at wrappedFn (node:internal/errors:540:14)
    at ChildProcess.exithandler (node:child_process:417:12)
    at ChildProcess._handle.onexit (node:internal/child_process:335:5) {{
  code: 1,
  killed: false,
  signal: null,
  cmd: 'xcrun simctl list devices --json',
  stdout: '',
  stderr: '{cause}\\n'
}}"
    );
    let avdmanager = "/Users/test/Library/Android/sdk/cmdline-tools/latest/bin/avdmanager";
    let avdmanager_error = format!(
        "Error: spawn {avdmanager} ENOENT
    at ChildProcess._handle.onexit (node:internal/child_process:316:19)
    at onErrorNT (node:internal/child_process:524:16) {{
  errno: -2,
  code: 'ENOENT',
  syscall: 'spawn {avdmanager}',
  path: '{avdmanager}',
  spawnargs: [ 'list', 'avd' ],
  cmd: '{avdmanager} list avd',
  stdout: '',
  stderr: ''
}}"
    );
    let (service, fake) = fixture(Options::default()).await;
    let android = "[android-utils] Failed to run `avdmanager list avd`:";
    *fake.discovery_errors.lock().unwrap() = json!([
        { "message": SIMCTL, "error": simctl_error },
        { "message": android, "error": avdmanager_error },
    ]);
    let state = enable(&service).await;
    let detail = state["hostStatusDetail"].as_str().unwrap();
    let expected = format!(
        "{SIMCTL} Error: Command failed: xcrun simctl list devices --json {cause}\n{android} Error: spawn {avdmanager} ENOENT"
    );
    assert_eq!(detail, expected);
    assert!(!detail.contains("    at ") && !detail.contains("stderr:"));
    })
    .await;
}

/// `DeviceService.test.ts:1039`.
#[tokio::test]
async fn keeps_the_last_simulators_while_simctl_cannot_list_them_and_drops_them_once_it_can() {
    in_time(async {
        let (service, fake) = fixture(Options::default()).await;
        let simulator = device("iphone", "iPhone", "ios", "iOS 26", true);
        let pixel = device("pixel", "iPhone", "android", "iOS 26", true);
        fake.devices.lock().unwrap().extend([simulator, pixel]);
        enable_agents(&service).await;
        service.agent_readiness_if_supported(None).await.unwrap();
        fake.devices.lock().unwrap().clear();
        *fake.discovery_errors.lock().unwrap() = json!([{ "message": SIMCTL }]);
        let failed = service.list().await.unwrap();
        assert_eq!(ids(&failed), ["iphone", AVD]);
        let status = json!({ "status": "ready", "detail": SIMCTL, "incompletePlatforms": ["ios"] });
        assert_eq!(failed["hostStatuses"]["local"], status);
        service.agent_readiness_if_supported(None).await.unwrap();
        assert_eq!(service.state()["hostStatuses"]["local"], status);
        *fake.discovery_errors.lock().unwrap() = json!([]);
        let recovered = service.list().await.unwrap();
        assert_eq!(ids(&recovered), [AVD]);
        assert_eq!(
            recovered["hostStatuses"]["local"],
            json!({ "status": "ready" })
        );
    })
    .await;
}

/// `DeviceService.test.ts:1073`, without the wait.
#[tokio::test]
async fn keeps_the_devices_of_listable_platforms_when_the_hub_does_not_answer() {
    in_time(async {
        for (ios, android, incomplete, kept) in [
            (true, true, json!(["ios", "android"]), vec!["iphone", AVD]),
            (true, false, json!(["ios"]), vec!["iphone"]),
            (false, true, json!(["android"]), vec![AVD]),
        ] {
            let (service, fake) = fixture(Options::default()).await;
            fake.android_available.store(android, Ordering::SeqCst);
            fake.ios_available.store(ios, Ordering::SeqCst);
            let phone = device("iphone", "iPhone", "ios", "iOS 26", true);
            fake.devices.lock().unwrap().push(phone);
            enable(&service).await;
            fake.listing_hangs.store(true, Ordering::SeqCst);
            let timed_out = service.list().await.unwrap();
            assert_eq!(ids(&timed_out), kept);
            assert_eq!(
                timed_out["hostStatuses"]["local"],
                json!({
                    "status": "ready",
                    "detail": "The device hub did not answer within 40 seconds.",
                    "incompletePlatforms": incomplete,
                })
            );
        }
    })
    .await;
}

/// `DeviceService.test.ts:1112`, without the wait.
#[tokio::test]
async fn does_not_open_a_retained_pre_boot_entry_when_the_post_boot_listing_is_incomplete() {
    in_time(async {
        let shared: Arc<Mutex<Option<Arc<Fake>>>> = Arc::default();
        let after_boot = Arc::clone(&shared);
        let options = Options {
            on_boot: Some(Arc::new(move || {
                let fake = after_boot.lock().unwrap().take().unwrap();
                fake.listing_hangs.store(true, Ordering::SeqCst);
                ready(()).boxed()
            })),
            ..Options::default()
        };
        let (service, fake) = fixture(options).await;
        *shared.lock().unwrap() = Some(fake);
        enable(&service).await;
        let error = open(&service, "boot-timeout", AVD).await.unwrap_err();
        assert_eq!(error.tag(), "DeviceNotFoundError");
        assert!(sessions(&service).is_empty());
    })
    .await;
}

fn boot_fails(error: Value) -> Options {
    Options {
        boot_error: Some(error),
        ..Options::default()
    }
}

/// `DeviceService.test.ts:1134`.
#[tokio::test]
async fn normalizes_boot_failures() {
    in_time(async {
    for (diagnostic, reason, message) in [
        (
            "Insufficient disk space at /private/user/path",
            "disk_space",
            "not enough free disk space",
        ),
        (
            "Timed out spawning /private/user/command",
            "timeout",
            "did not become ready in time",
        ),
        (
            "The emulator process exited with code 1.\nTry manually: emulator -avd Pixel_API_35",
            "launch_failed",
            "could not start",
        ),
    ] {
        let (service, _) = fixture(boot_fails(json!({ "error": diagnostic }))).await;
        enable(&service).await;
        let error = open(&service, "boot-failure", AVD).await.unwrap_err();
        assert_eq!(error.tag(), "DeviceBootError");
        assert_eq!(error.0["reason"], reason);
        let text = error.message();
        assert!(text.contains(message) && text.contains(diagnostic), "{text}");
        assert_eq!(service.state()["bootingDevices"], json!([]));
    }
    })
    .await;
}

/// `DeviceService.test.ts:1170`.
#[tokio::test]
async fn includes_nested_hub_boot_diagnostics_and_bounds_them_to_2000_characters() {
    in_time(async {
        let lines = "diagnostic output\n".repeat(200);
        let diagnostic = format!("Error: emulator binary missing\n{lines}");
        let nested = json!({ "message": "Failed to launch emulator binary", "error": diagnostic });
        let answer = json!({ "error": "Failed to spawn emulator", "errors": [nested] });
        let (service, _) = fixture(boot_fails(answer)).await;
        enable(&service).await;
        let error = open(&service, "nested-boot-failure", AVD)
            .await
            .unwrap_err();
        assert_eq!(error.tag(), "DeviceBootError");
        let expected =
            format!("Failed to spawn emulator\n\nFailed to launch emulator binary\n\n{diagnostic}");
        let diagnostics = error.0["diagnostics"].as_str().unwrap();
        assert_eq!(diagnostics, format!("{}…", &expected[..1_999]));
        assert_eq!(diagnostics.chars().count(), 2_000);
        assert!(error.message().contains(diagnostics));
        let decoded = DeviceError(serde_json::from_str(&error.0.to_string()).unwrap());
        assert_eq!(decoded.message(), error.message());
        assert_eq!(service.state()["bootingDevices"], json!([]));
    })
    .await;
}

/// `DeviceService.test.ts:1197`.
#[tokio::test]
async fn keeps_shutdown_successful_when_subsequent_discovery_fails() {
    in_time(async {
        let options = Options {
            fail_list_after_shutdown: true,
            ..Options::default()
        };
        let (service, _) = fixture(options).await;
        enable(&service).await;
        let session = open_avd(&service, "shutdown-refresh").await;
        let device_id = session["deviceId"].as_str().unwrap();
        let close =
            json!({ "threadId": "shutdown-refresh", "deviceId": device_id, "shutdown": true });
        service.close(close).await.unwrap();
        assert!(sessions(&service).is_empty());
        assert_eq!(booted(&service.state(), device_id), false);
    })
    .await;
}

/// A simulator behind serve-sim's cached capture.
#[derive(Default)]
struct Capture {
    is_off: AtomicBool,
    capture: Mutex<Option<usize>>,
    generation: AtomicUsize,
}

impl Capture {
    fn answer(&self, id: &str, path: &str, body: Option<&Value>) -> (u16, Value) {
        match path {
            "/api/devices" => {
                let phone = phone(id, !self.is_off.load(Ordering::SeqCst));
                return (200, json!({ "emulators": [], "simulators": [phone] }));
            }
            "/vendor/serve-sim/grid/api/start" => {
                let mut capture = self.capture.lock().unwrap();
                if capture.is_none() {
                    *capture = Some(self.generation.fetch_add(1, Ordering::SeqCst) + 1);
                }
            }
            "/vendor/serve-sim/grid/api/shutdown" => {
                assert_eq!(body, Some(&json!({ "udid": id })));
                *self.capture.lock().unwrap() = None;
                self.is_off.store(true, Ordering::SeqCst);
            }
            // This route powers off without releasing serve-sim's cached capture.
            "/api/devices/shutdown" => self.is_off.store(true, Ordering::SeqCst),
            "/api/devices/boot" => self.is_off.store(false, Ordering::SeqCst),
            _ => panic!("Unexpected hub path: {path}"),
        }
        (200, json!({ "ok": true, "id": id }))
    }
}

struct FakeLaunchers {
    capture: Arc<Capture>,
    launchers: Mutex<BTreeSet<String>>,
    /// The launcher, whether it still existed, since its close runs through it, and whether the
    /// device was still on.
    released: Mutex<Vec<(String, bool, bool)>>,
    pause_bind: Mutex<Option<Arc<Gate>>>,
    pruned: tokio::sync::Notify,
}

impl AgentDeviceLaunchers for FakeLaunchers {
    fn bind(&self, session: &str, _target_args: &[String]) -> Answer<'_, String> {
        let session = session.to_owned();
        let bind = async move {
            let pause = self.pause_bind.lock().unwrap().clone();
            if let Some(gate) = pause {
                gate.pass().await;
            }
            self.launchers.lock().unwrap().insert(session.clone());
            Ok(session)
        };
        bind.boxed()
    }

    fn prune<'a>(&'a self, live: &'a HashSet<String>) -> BoxFuture<'a, ()> {
        let prune = async move {
            self.launchers
                .lock()
                .unwrap()
                .retain(|session| live.contains(session));
            self.pruned.notify_one();
        };
        prune.boxed()
    }

    fn release(&self, launcher: &str) -> Option<BoxFuture<'_, ()>> {
        let launcher = launcher.to_owned();
        let release = async move {
            let existed = self.launchers.lock().unwrap().contains(&launcher);
            let is_on = !self.capture.is_off.load(Ordering::SeqCst);
            self.released
                .lock()
                .unwrap()
                .push((launcher, existed, is_on));
        };
        Some(release.boxed())
    }
}

fn simulator_host(devices: DeviceOperations) -> DeviceHost {
    let summary = summary("local", "local", "Simulator host", &["ios"]);
    let ready = ready_host(devices, no_commands());
    steady_host("local", "This machine", summary, ready)
}

/// `DeviceService.test.ts:1214`.
#[tokio::test]
async fn powering_off_releases_ios_capture_and_the_launchers_so_reopening_starts_fresh() {
    in_time(async {
        const ID: &str = "11111111-1111-1111-1111-111111111111";
        const THREAD: &str = "capture-recovery";
        const OTHER: &str = "capture-recovery-other";
        for operation in ["shutdown", "close"] {
            let capture = Arc::new(Capture::default());
            let hub = Arc::clone(&capture);
            let hub = http(move |path, body| hub.answer(ID, &path, body.as_ref()));
            let host = simulator_host(hub_operations("local", hub, no_commands(), |_| true));
            let launchers = Arc::new(FakeLaunchers {
                capture: Arc::clone(&capture),
                launchers: Mutex::new(["t3-from-a-previous-run".to_owned()].into()),
                released: Mutex::default(),
                pause_bind: Mutex::default(),
                pruned: tokio::sync::Notify::new(),
            });
            let fake: Arc<dyn AgentDeviceLaunchers> = Arc::clone(&launchers) as _;
            let service = service_on(on(), [host], None, Some(fake)).await;
            let bound = || launchers.launchers.lock().unwrap().clone();
            let released = || launchers.released.lock().unwrap().clone();
            let only = |session: &str| BTreeSet::from([session.to_owned()]);
            assert_eq!(bound(), BTreeSet::new());
            let bind = |thread: &'static str| {
                let service = service.clone();
                async move {
                    let input = json!({ "threadId": thread, "deviceId": ID, "platform": "ios" });
                    service.open(input, None).await.unwrap();
                    service
                        .agent_launcher(thread, "local", ID, &[])
                        .await
                        .unwrap();
                    agent_device_session(thread, "local", ID)
                }
            };
            let retire = |shuts_down: bool| {
                let service = service.clone();
                async move {
                    if operation == "shutdown" {
                        service
                            .shutdown(json!({ "deviceId": ID, "platform": "ios" }))
                            .await
                    } else if shuts_down {
                        let input = json!({ "threadId": THREAD, "deviceId": ID, "shutdown": true });
                        service.close(input).await
                    } else {
                        service.close(json!({ "threadId": THREAD })).await
                    }
                }
            };
            let session = bind(THREAD).await;
            let first_other = bind(OTHER).await;
            assert_eq!(*capture.capture.lock().unwrap(), Some(1));
            assert_eq!(bound().len(), 2);
            retire(true).await.unwrap();
            assert_eq!(*capture.capture.lock().unwrap(), None);
            assert!(sessions(&service).is_empty());
            assert_eq!(bound(), BTreeSet::new());
            // Retiring a session ends its agent-device session too, which releases the device claim.
            // Powering the device off retires the other thread's session on it as well.
            let ended: BTreeSet<_> = released().into_iter().collect();
            // agent-device can close the session's app only while the device is on.
            let expected = [(session.clone(), true, true), (first_other, true, true)];
            assert_eq!(ended, BTreeSet::from(expected));
            assert_eq!(released().len(), 2);
            // A device_open that was still preparing when the close landed.
            let late = service.agent_launcher(THREAD, "local", ID, &[]).await;
            assert_eq!(late, Ok(None));
            assert_eq!(bound(), BTreeSet::new());
            assert_eq!(bind(THREAD).await, session);
            // Reopening the same device ends nothing.
            assert_eq!(released().len(), 2);
            assert_eq!(*capture.capture.lock().unwrap(), Some(2));
            assert_eq!(sessions(&service).len(), 1);
            let other_session = bind(OTHER).await;
            service.close(json!({ "threadId": OTHER })).await.unwrap();
            assert_eq!(bound(), only(&session));
            assert_eq!(released()[2..], [(other_session.clone(), true, true)]);
            assert_ne!(other_session, session);

            // A caller interrupted after retirement committed, while a bind holds the launcher lock.
            let gate = Arc::new(Gate::default());
            *launchers.pause_bind.lock().unwrap() = Some(Arc::clone(&gate));
            let binder = service.clone();
            let binding =
                tokio::spawn(async move { binder.agent_launcher(THREAD, "local", ID, &[]).await });
            gate.entered.notified().await;
            let mut updates = service.subscribe();
            let retiring = tokio::spawn(retire(false));
            assert_eq!(updates.recv().await.unwrap()["sessions"], json!([]));
            service.refresh_hosts().await.unwrap();
            assert!(sessions(&service).is_empty());
            retiring.abort();
            gate.proceed.notify_one();
            binding.await.unwrap().unwrap();
            let _ = retiring.await;
            let pruned = async {
                while !bound().is_empty() {
                    launchers.pruned.notified().await;
                }
            };
            tokio::time::timeout(Duration::from_secs(30), pruned)
                .await
                .unwrap();
        }
    })
    .await;
}

/// `DeviceService.test.ts:1396`.
#[tokio::test]
async fn leaves_a_session_its_host_leases_to_every_thread_open_when_one_thread_closes() {
    in_time(async {
        const ID: &str = "33333333-3333-3333-3333-333333333333";
        let capture = Arc::new(Capture::default());
        let hub = Arc::clone(&capture);
        let hub = http(move |path, body| hub.answer(ID, &path, body.as_ref()));
        let mut devices = hub_operations("local", hub, no_commands(), |_| true);
        devices.agent_endpoint = Some(Arc::new(|_| {
            let binding = AgentDeviceBinding {
                base_url: "http://agent.test".to_owned(),
                token: "agent-token".to_owned(),
                agent_device_id: None,
                session: Some("lease-session".to_owned()),
                state_dir: None,
                install_directory: None,
            };
            Box::pin(async move { Ok(binding) })
        }));
        let agents = agent_ready(ready_host(devices.clone(), no_commands()), None);
        let mut host = simulator_host(devices);
        host.ensure_agent_ready = Arc::new(move |_| {
            let agents = agents.clone();
            Box::pin(async move { Ok(agents) })
        });
        let launchers = Arc::new(FakeLaunchers {
            capture,
            launchers: Mutex::default(),
            released: Mutex::default(),
            pause_bind: Mutex::default(),
            pruned: tokio::sync::Notify::new(),
        });
        let configure: ConfigureAgent =
            Arc::new(|_, _, _| ready(Ok("agent-device.json".to_owned())).boxed());
        let settings = json!({ "enableDeviceSupport": true, "enableAgentDeviceAccess": true });
        let fake: Arc<dyn AgentDeviceLaunchers> = Arc::clone(&launchers) as _;
        let service = service_on(settings, [host], Some(configure), Some(fake)).await;
        for thread in ["pool-a", "pool-b"] {
            let input = json!({ "threadId": thread, "deviceId": ID, "platform": "ios" });
            service.open(input, None).await.unwrap();
            let agent = service.agent_target(thread, "local", ID).await.unwrap();
            assert_eq!(agent.session, "lease-session");
            let launcher = service
                .agent_launcher(thread, "local", ID, &agent.args)
                .await;
            assert!(launcher.unwrap().is_some());
        }
        service
            .close(json!({ "threadId": "pool-a" }))
            .await
            .unwrap();
        assert!(launchers.released.lock().unwrap().is_empty());
    })
    .await;
}

/// `DeviceService.test.ts:1492`.
#[tokio::test]
async fn an_ios_shutdown_serve_sim_rejects_succeeds_only_when_the_hub_reports_the_simulator_off() {
    in_time(async {
        const ID: &str = "22222222-2222-2222-2222-222222222222";
        for (hub_reports, succeeds) in [("off", true), ("booted", false), ("missing", false)] {
            let paths: Arc<Mutex<Vec<String>>> = Arc::default();
            let (seen, listed) = (Arc::clone(&paths), Mutex::new("booted"));
            let hub = http(move |path, _| {
                seen.lock().unwrap().push(path.clone());
                let mut listed = listed.lock().unwrap();
                match path.as_str() {
                    "/api/devices" if *listed == "missing" => {
                        let errors = json!([{ "message": "simctl list failed" }]);
                        (
                            200,
                            json!({ "emulators": [], "simulators": [], "errors": errors }),
                        )
                    }
                    "/api/devices" => {
                        let phone = phone(ID, *listed == "booted");
                        (
                            200,
                            json!({ "emulators": [], "simulators": [phone], "errors": [] }),
                        )
                    }
                    // serve-sim runs `simctl shutdown` bare and returns its failure as-is.
                    "/vendor/serve-sim/grid/api/shutdown" => {
                        *listed = hub_reports;
                        let error = "Unable to shutdown device in current state: Shutdown";
                        (500, json!({ "ok": false, "error": error }))
                    }
                    _ => panic!("Unexpected hub path: {path}"),
                }
            });
            let host = simulator_host(hub_operations("local", hub, no_commands(), |_| true));
            let service = service_on(on(), [host], None, None).await;
            service.list().await.unwrap();
            let input = json!({ "deviceId": ID, "platform": "ios" });
            assert_eq!(
                service.shutdown(input).await.is_ok(),
                succeeds,
                "{hub_reports}"
            );
            let paths = paths.lock().unwrap();
            let shutdowns = paths.iter().filter(|path| path.ends_with("shutdown"));
            assert_eq!(
                shutdowns.collect::<Vec<_>>(),
                ["/vendor/serve-sim/grid/api/shutdown"]
            );
            assert_eq!(booted(&service.state(), ID), !succeeds, "{hub_reports}");
        }
    })
    .await;
}

async fn opened_emulator() -> (DeviceServiceWithHosts, Arc<Fake>) {
    let (service, fake) = fixture(Options::default()).await;
    enable(&service).await;
    assert_eq!(
        open_avd(&service, "android-close").await["deviceId"],
        EMULATOR
    );
    (service, fake)
}

fn closing(shutdown: bool) -> Value {
    json!({ "threadId": "android-close", "shutdown": shutdown })
}

/// `DeviceService.test.ts:1611`.
#[tokio::test]
async fn closes_the_session_on_a_retry_once_the_emulator_has_exited() {
    in_time(async {
        let (service, fake) = opened_emulator().await;
        // The hub's `adb emu kill` fails once the serial is gone, so every attempt is rejected.
        fake.fail_shutdown.store(true, Ordering::SeqCst);
        assert!(service.close(closing(true)).await.is_err());
        assert_eq!(sessions(&service).len(), 1);
        fake.booted.store(false, Ordering::SeqCst);
        service.close(closing(true)).await.unwrap();
        assert!(sessions(&service).is_empty());
    })
    .await;
}

/// `DeviceService.test.ts:1626`.
#[tokio::test]
async fn keeps_the_session_after_a_rejected_shutdown_when_adb_does_not_confirm_the_exit() {
    in_time(async {
        let offline = "List of devices attached\nemulator-5554\toffline\n";
        for result in [output(0, offline, ""), output(1, "", "adb: no server")] {
            let (service, fake) = opened_emulator().await;
            fake.fail_shutdown.store(true, Ordering::SeqCst);
            *fake.adb_devices.lock().unwrap() = Some(result);
            assert!(service.close(closing(true)).await.is_err());
            assert_eq!(sessions(&service).len(), 1);
        }
    })
    .await;
}

/// `DeviceService.test.ts:1643`, without the wait.
#[tokio::test]
async fn waits_for_an_emulator_the_hub_takes_longer_than_15_seconds_to_see_exit() {
    in_time(async {
        // The hub allows the emulator 30 seconds to leave adb after the kill.
        const { assert!(ANDROID_SHUTDOWN_TIMEOUT.as_secs() > 30) };
        let (service, fake) = opened_emulator().await;
        let gate = Arc::new(Gate::default());
        *fake.shutdown_gate.lock().unwrap() = Some(Arc::clone(&gate));
        let closer = service.clone();
        let close = tokio::spawn(async move { closer.close(closing(true)).await });
        gate.entered.notified().await;
        assert_eq!(sessions(&service).len(), 1);
        gate.proceed.notify_one();
        close.await.unwrap().unwrap();
        assert!(sessions(&service).is_empty());
    })
    .await;
}

/// `DeviceService.test.ts:1657`.
#[tokio::test]
async fn retains_hub_inventory_when_avd_enumeration_fails_and_recovers_on_retry() {
    in_time(async {
    for host_id in ["local", "ssh-fixture"] {
        let enumeration = Arc::new(Mutex::new(output(1, "private stdout", "private stderr")));
        let commands = Arc::clone(&enumeration);
        let commands: Commands = Arc::new(move |_, _| commands.lock().unwrap().clone());
        let mut hub_devices = vec![
            device("iphone", "iPhone", "ios", "test", true),
            device("phone", "Pixel", "android", "test", true),
            device(EMULATOR, "Running_AVD", "android", "test", true),
        ];
        hub_devices[1]["physical"] = json!(true);
        let list = json!({ "simulators": hub_devices[..1], "emulators": hub_devices[1..] });
        let hub = http(move |_, _| (200, list.clone()));
        let devices = hub_operations(host_id, hub, Arc::clone(&commands), |_| true);
        let kind = if host_id == "local" { "local" } else { "ssh" };
        let summary = summary(host_id, kind, "Test device host", &["android"]);
        let ready = ready_host(devices, commands);
        let host = steady_host(host_id, "Test device host", summary, ready);
        let service = service_on(on(), [host], None, None).await;

        let on_host = |mut device: Value| {
            device["hostId"] = json!(host_id);
            device
        };
        let mut expected: Vec<Value> = hub_devices.into_iter().map(on_host).collect();
        let incomplete = service.list().await.unwrap();
        assert_eq!(*list_of(&incomplete["devices"]), expected);
        let detail = "Could not list Android virtual devices (emulator -list-avds, exit code 1). Discovered devices remain available.";
        assert_eq!(
            incomplete["hostStatuses"][host_id],
            json!({ "status": "ready", "androidDiscoveryIncomplete": true, "detail": detail })
        );
        if host_id == "local" {
            assert_eq!(incomplete["hostStatusDetail"], detail);
        }

        let avds = "Running_AVD\r\nStopped_AVD\nStopped_AVD\n";
        *enumeration.lock().unwrap() = output(0, avds, "");
        let recovered = service.retry_host(host_id).await.unwrap();
        let stopped = device("Stopped_AVD", "Stopped_AVD", "android", "Android", false);
        expected.push(on_host(stopped));
        assert_eq!(*list_of(&recovered["devices"]), expected);
        assert_eq!(recovered["hostStatuses"][host_id], json!({ "status": "ready" }));
        assert_eq!(recovered.get("hostStatusDetail"), None);
    }
    })
    .await;
}

/// `DeviceService.test.ts:1743`.
#[tokio::test]
async fn retry_keeps_device_and_agent_consent_unchanged() {
    in_time(async {
        let (service, fake) = fixture(Options::default()).await;
        let agent_starts = || fake.agent_starts.load(Ordering::SeqCst);
        service.retry_host("local").await.unwrap();
        assert!(fake.starts.lock().unwrap().is_empty());
        assert_eq!(agent_starts(), 0);
        enable(&service).await;
        service.retry_host("local").await.unwrap();
        assert_eq!(agent_starts(), 0);
        configure(&service, json!({ "agentAccessEnabled": true })).await;
        let before = agent_starts();
        service.retry_host("local").await.unwrap();
        assert_eq!(agent_starts(), before + 1);
    })
    .await;
}

/// `DeviceService.test.ts:1759`.
#[tokio::test]
async fn failed_read_only_discovery_preserves_lifecycle_status_and_installed_inventory() {
    in_time(async {
        let options = Options {
            inspect_error: true,
            ..Options::default()
        };
        let (service, fake) = fixture(options).await;
        let state = service.inspect().await;
        assert_eq!(state["supportsToolInspection"], true);
        assert_eq!(state["hostStatus"], "disabled");
        let host = &state["hosts"][0];
        assert_eq!(host["hubInstalled"], true);
        let error = host["toolInspectionError"].as_str().unwrap();
        assert!(error.contains("Reconnect the host"));
        assert!(fake.starts.lock().unwrap().is_empty());
    })
    .await;
}

/// `DeviceService.test.ts:1771`.
#[tokio::test]
async fn manual_updates_install_only_the_selected_tool_without_enabling_or_starting_anything() {
    in_time(async {
        let installed: Arc<Mutex<Vec<String>>> = Arc::default();
        let tools = Arc::clone(&installed);
        let options = Options {
            install_tool: Some(Arc::new(move |tool| {
                tools.lock().unwrap().push(tool);
                ready(Ok(())).boxed()
            })),
            ..Options::default()
        };
        let (service, fake) = fixture(options).await;
        let before = service.state();
        let state = service.update_tool("agent").await.unwrap();
        assert_eq!(*installed.lock().unwrap(), ["agent"]);
        assert_eq!(state["supportsToolUpdate"], true);
        assert_eq!(state["hostStatus"], before["hostStatus"]);
        assert_eq!(state["agentAccessEnabled"], before["agentAccessEnabled"]);
        assert!(state["revision"].as_i64() > before["revision"].as_i64());
        assert!(fake.starts.lock().unwrap().is_empty());
        assert_eq!(fake.agent_starts.load(Ordering::SeqCst), 0);
        assert!(fake.requests.lock().unwrap().is_empty());
        service.update_tool("hub").await.unwrap();
        assert_eq!(*installed.lock().unwrap(), ["agent", "hub"]);
    })
    .await;
}

/// `DeviceService.test.ts:1802`.
#[tokio::test]
async fn failed_manual_installation_leaves_lifecycle_state_unchanged_and_can_be_retried() {
    in_time(async {
        let attempts = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&attempts);
        let options = Options {
            install_tool: Some(Arc::new(move |_| {
                let is_first = counted.fetch_add(1, Ordering::SeqCst) == 0;
                let cause = json!({ "name": "Error", "message": "offline" });
                let error = DeviceError::operation("update device tool", "command_failed", cause);
                ready(if is_first { Err(error) } else { Ok(()) }).boxed()
            })),
            ..Options::default()
        };
        let (service, fake) = fixture(options).await;
        let before = service.state();
        assert!(service.update_tool("agent").await.is_err());
        assert_eq!(service.state(), before);
        service.update_tool("agent").await.unwrap();
        assert_eq!(attempts.load(Ordering::SeqCst), 2);
        assert!(fake.starts.lock().unwrap().is_empty());
        assert_eq!(fake.agent_starts.load(Ordering::SeqCst), 0);
    })
    .await;
}

fn answering(on_close: impl Fn() -> &'static str + Send + Sync + 'static) -> Options {
    Options {
        on_close: Some(Arc::new(move || ready(on_close()).boxed())),
        ..Options::default()
    }
}

/// `DeviceService.test.ts:2038`.
#[tokio::test]
async fn releases_only_the_callers_session_keeps_the_device_booted_and_is_idempotent() {
    in_time(async {
        let (service, fake) = fixture(Options::default()).await;
        enable_agents(&service).await;
        let session = open_avd(&service, "closing").await;
        open(&service, "other", EMULATOR).await.unwrap();
        let close = json!({ "threadId": "closing", "deviceId": session["deviceId"] });
        service.close(close.clone()).await.unwrap();
        service.close(close).await.unwrap();
        let name = agent_device_session("closing", "local", EMULATOR);
        let params = json!({ "command": "close", "session": name, "positionals": [], "flags": {} });
        assert_eq!(
            *fake.closed_sessions.lock().unwrap(),
            [json!({
                "jsonrpc": "2.0",
                "id": name,
                "method": "agent_device.command",
                "params": params,
            })]
        );
        let kept = sessions(&service);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0]["threadId"], "other");
        assert_eq!(booted(&service.state(), EMULATOR), true);
        assert_eq!(fake.requested("/shutdown"), 0);
    })
    .await;
}

/// `DeviceService.test.ts:2066`.
#[tokio::test]
async fn retains_retryable_state_when_the_agent_session_does_not_close() {
    in_time(async {
        for failure in ["reject", "http_error", "malformed"] {
            let fails = Arc::new(AtomicBool::new(true));
            let failing = Arc::clone(&fails);
            let on_close = move || {
                let fails = failing.load(Ordering::SeqCst);
                if fails { failure } else { "ok" }
            };
            let (service, fake) = fixture(answering(on_close)).await;
            enable_agents(&service).await;
            open_avd(&service, "android-close").await;
            assert!(service.close(closing(true)).await.is_err(), "{failure}");
            assert_eq!(sessions(&service).len(), 1);
            assert_eq!(fake.requested("/shutdown"), 0);
            fails.store(false, Ordering::SeqCst);
            let close = json!({ "threadId": "android-close" });
            service.close(close).await.unwrap();
            assert!(sessions(&service).is_empty());
            assert_eq!(fake.closed_sessions.lock().unwrap().len(), 2);
        }
    })
    .await;
}

/// `DeviceService.test.ts:2094`.
#[tokio::test]
async fn closing_an_unknown_device_with_shutdown_reports_not_found() {
    in_time(async {
        let (service, _) = fixture(answering(|| "missing")).await;
        let error = service
            .close(json!({ "threadId": "missing", "deviceId": "missing", "shutdown": true }))
            .await
            .unwrap_err();
        assert_eq!(error.0["reason"], "command_failed");
        assert!(error.message().contains("no shutdown was attempted"));
        service
            .close(json!({ "threadId": "missing", "deviceId": "missing" }))
            .await
            .unwrap();
    })
    .await;
}

#[tokio::test]
async fn accepts_a_missing_agent_session() {
    in_time(async {
        for shutdown in [false, true] {
            let (service, fake) = fixture(answering(|| "missing")).await;
            enable_agents(&service).await;
            open_avd(&service, "android-close").await;
            service.close(closing(shutdown)).await.unwrap();
            assert!(sessions(&service).is_empty());
            assert_eq!(fake.requested("/shutdown") > 0, shutdown);
        }
    })
    .await;
}

/// `DeviceService.test.ts:2114`.
#[tokio::test]
async fn retries_shutdown_after_the_first_attempt_already_released_the_agent_session() {
    in_time(async {
        let released = AtomicBool::new(false);
        let on_close = move || {
            let was_released = released.swap(true, Ordering::SeqCst);
            if was_released { "missing" } else { "ok" }
        };
        let (service, fake) = fixture(answering(on_close)).await;
        enable_agents(&service).await;
        open_avd(&service, "android-close").await;
        fake.fail_shutdown.store(true, Ordering::SeqCst);
        assert!(service.close(closing(true)).await.is_err());
        assert_eq!(sessions(&service).len(), 1);
        fake.fail_shutdown.store(false, Ordering::SeqCst);
        service.close(closing(true)).await.unwrap();
        assert!(sessions(&service).is_empty());
    })
    .await;
}

/// `DeviceService.test.ts:2146`.
#[tokio::test]
async fn releases_the_post_boot_agent_target_session_for_a_cold_avd() {
    in_time(async {
        let (service, fake) = fixture(Options::default()).await;
        enable_agents(&service).await;
        let before = service
            .agent_target("cold-avd", "local", AVD)
            .await
            .unwrap();
        let session = open_avd(&service, "cold-avd").await;
        assert_eq!(session["deviceId"], EMULATOR);
        let after = service
            .agent_target("cold-avd", "local", EMULATOR)
            .await
            .unwrap();
        assert_ne!(after.args[3], before.args[3]);
        assert_eq!(after.args[..3], ["--config", "/host.json", "--session"]);
        service
            .close(json!({ "threadId": "cold-avd" }))
            .await
            .unwrap();
        let closed = fake.closed_sessions.lock().unwrap();
        assert_eq!(closed.len(), 1);
        assert_eq!(closed[0]["params"]["session"], after.args[3]);
    })
    .await;
}

/// `DeviceService.test.ts:2171`.
#[tokio::test]
async fn retains_an_ssh_record_during_reconnect_and_releases_it_on_retry() {
    in_time(async {
        let (service, fake) = fixture(Options::default()).await;
        *fake.kind.lock().unwrap() = "ssh";
        enable_agents(&service).await;
        open_avd(&service, "ssh-reconnect").await;
        let starts = fake.agent_starts.load(Ordering::SeqCst);
        let close = json!({ "threadId": "ssh-reconnect" });
        fake.online.store(false, Ordering::SeqCst);
        assert!(service.close(close.clone()).await.is_err());
        assert_eq!(sessions(&service).len(), 1);
        assert!(fake.closed_sessions.lock().unwrap().is_empty());
        assert_eq!(fake.agent_starts.load(Ordering::SeqCst), starts);
        fake.online.store(true, Ordering::SeqCst);
        service.close(close).await.unwrap();
        assert!(sessions(&service).is_empty());
        assert_eq!(fake.closed_sessions.lock().unwrap().len(), 1);
    })
    .await;
}

/// `DeviceService.test.ts:2190`.
#[tokio::test]
async fn releases_peer_claims_before_a_close_shuts_down() {
    in_time(async {
        let (service, fake) = fixture(Options::default()).await;
        enable_agents(&service).await;
        open_avd(&service, "android-close").await;
        open(&service, "peer", EMULATOR).await.unwrap();
        service.close(closing(true)).await.unwrap();
        assert!(sessions(&service).is_empty());
        service.close(json!({ "threadId": "peer" })).await.unwrap();
        assert!(sessions(&service).is_empty());
        let closed = fake.closed_sessions.lock().unwrap();
        let closed = closed.iter().map(|body| body["params"]["session"].as_str());
        let closed: Vec<&str> = closed.map(Option::unwrap).collect();
        let names = ["android-close", "peer"];
        assert_eq!(
            closed,
            names.map(|thread| agent_device_session(thread, "local", EMULATOR))
        );
    })
    .await;
}

/// `DeviceService.test.ts:2211`.
#[tokio::test]
async fn publishes_a_reopened_session_only_after_the_old_claim_is_released_and_removed() {
    in_time(async {
        let gate = Arc::new(Gate::default());
        let releasing = Arc::clone(&gate);
        let (entered, mut opened) = tokio::sync::mpsc::unbounded_channel();
        let options = Options {
            on_close: Some(Arc::new(move || {
                let gate = Arc::clone(&releasing);
                let release = async move {
                    gate.pass().await;
                    "ok"
                };
                release.boxed()
            })),
            on_platform_availability: Some(Arc::new(move || entered.send(()).unwrap())),
            ..Options::default()
        };
        let (service, _) = fixture(options).await;
        enable_agents(&service).await;
        let session = open_avd(&service, "reopen").await;
        opened.recv().await.unwrap();
        let mut publications = service.subscribe();
        let closer = service.clone();
        let close = json!({ "threadId": "reopen" });
        let closing = tokio::spawn(async move { closer.close(close).await });
        gate.entered.notified().await;
        let opener = service.clone();
        let opening = tokio::spawn(async move { open(&opener, "reopen", EMULATOR).await });
        opened.recv().await.unwrap();
        gate.proceed.notify_one();
        closing.await.unwrap().unwrap();
        let reopened = opening.await.unwrap().unwrap();
        let mut published = Vec::new();
        while let Ok(state) = publications.try_recv() {
            published.push(match list_of(&state["sessions"]).as_slice() {
                [] => "none",
                sessions if sessions.contains(&reopened) => "reopened",
                sessions if sessions.contains(&session) => "old",
                _ => "unknown",
            });
        }
        published.dedup();
        assert_eq!(published, ["none", "reopened"]);
    })
    .await;
}

fn listing_host(id: &str, label: &str, device_ids: &[&str]) -> DeviceHost {
    let platform = |id: &str| {
        if id.starts_with("Pixel") {
            "android"
        } else {
            "ios"
        }
    };
    let devices = device_ids.iter();
    let devices = devices.map(|id| device(id, id, platform(id), "test", true));
    let listed = json!({ "devices": devices.collect::<Vec<_>>() });
    let operations = DeviceOperations {
        list: Arc::new(move || {
            let listed = listed.clone();
            Box::pin(async move { Ok(listed) })
        }),
        boot: Arc::new(|device, _| Box::pin(async move { Ok(device.id) })),
        attach: Arc::new(|_| Box::pin(async { Ok(()) })),
        shutdown: Arc::new(|_| Box::pin(async { Ok(()) })),
        screenshot: Arc::new(|_| Box::pin(async { Ok(Vec::new()) })),
        agent_endpoint: None,
        ends_devices: false,
    };
    // Opening an emulator checks its host for ffmpeg's H.264 encoder.
    let commands: Commands = Arc::new(|_, _| output(0, " V....D libx264", ""));
    let kind = if id == "local" { "local" } else { "ssh" };
    let summary = summary(id, kind, label, &["ios", "android"]);
    steady_host(id, label, summary, ready_host(operations, commands))
}

/// An Android AVD name, like Pixel_10 here, can exist on two hosts.
async fn two_hosts() -> DeviceServiceWithHosts {
    let hosts = [
        listing_host("local", "This machine", &["Pixel_10"]),
        listing_host("mac-mini", "Mac Mini", &["MAC-UDID", "Pixel_10"]),
    ];
    let service = service_on(on(), hosts, None, None).await;
    service.list().await.unwrap();
    service
}

async fn open_on(service: &DeviceServiceWithHosts, thread: &str, host: &str, device: &str) {
    let platform = if device.starts_with("Pixel") {
        "android"
    } else {
        "ios"
    };
    let input = json!({
        "threadId": thread,
        "hostId": host,
        "deviceId": device,
        "platform": platform,
    });
    service.open(input, None).await.unwrap();
}

fn this_machine() -> Value {
    json!({ "id": "local", "label": "This machine" })
}

fn mac_mini() -> Value {
    json!({ "id": "mac-mini", "label": "Mac Mini" })
}

fn assert_ambiguous(error: &LocateError) {
    let error = json!(error);
    assert_eq!(error["_tag"], "DeviceHostAmbiguousError");
    assert_eq!(error["deviceId"], "Pixel_10");
    let hosts = list_of(&error["hosts"]);
    assert_eq!(hosts.len(), 2);
    assert!(hosts.contains(&this_machine()) && hosts.contains(&mac_mini()));
}

const THREAD: &str = "thread-locate";

/// `DeviceService.test.ts:2331`.
#[tokio::test]
async fn finds_a_device_id_that_exists_only_on_another_host() {
    in_time(async {
        let service = two_hosts().await;
        let located = service.locate_device(None, "MAC-UDID").unwrap().unwrap();
        assert_eq!(located["hostId"], "mac-mini");
        assert_eq!(located["id"], "MAC-UDID");
    })
    .await;
}

/// `DeviceService.test.ts:2343`.
#[tokio::test]
async fn refuses_a_device_id_that_exists_on_two_hosts_and_names_both() {
    in_time(async {
        let service = two_hosts().await;
        assert_ambiguous(&service.locate_device(None, "Pixel_10").unwrap_err());
    })
    .await;
}

/// `DeviceService.test.ts:2356`.
#[tokio::test]
async fn keeps_an_explicit_host_id_and_says_which_host_has_the_device() {
    in_time(async {
        let service = two_hosts().await;
        let error = service
            .locate_device(Some("local"), "MAC-UDID")
            .unwrap_err();
        assert_eq!(
            json!(error),
            json!({
                "_tag": "DeviceOnOtherHostError",
                "deviceId": "MAC-UDID",
                "host": this_machine(),
                "hosts": [mac_mini()],
            })
        );
        let on_mac = service
            .locate_device(Some("mac-mini"), "Pixel_10")
            .unwrap()
            .unwrap();
        assert_eq!(on_mac["hostId"], "mac-mini");
        assert_eq!(on_mac["id"], "Pixel_10");
    })
    .await;
}

/// `DeviceService.test.ts:2377`.
#[tokio::test]
async fn finds_nothing_for_a_device_id_that_no_host_lists() {
    in_time(async {
        let service = two_hosts().await;
        for host in [None, Some("mac-mini"), Some("unknown-host")] {
            assert_eq!(service.locate_device(host, "Pixel_9"), Ok(None));
        }
    })
    .await;
}

/// `DeviceService.test.ts:2392`.
#[tokio::test]
async fn finds_an_open_device_by_id_on_whichever_host_it_is_on() {
    in_time(async {
        let service = two_hosts().await;
        open_on(&service, THREAD, "mac-mini", "MAC-UDID").await;
        let found = service
            .locate_session(THREAD, None, "MAC-UDID")
            .unwrap()
            .unwrap();
        assert_eq!(found["threadId"], THREAD);
        assert_eq!(found["hostId"], "mac-mini");
        assert_eq!(found["deviceId"], "MAC-UDID");
        let error = service
            .locate_session(THREAD, Some("local"), "MAC-UDID")
            .unwrap_err();
        let error = json!(error);
        assert_eq!(error["_tag"], "DeviceOnOtherHostError");
        assert_eq!(error["host"], this_machine());
        assert_eq!(error["hosts"], json!([mac_mini()]));
    })
    .await;
}

/// `DeviceService.test.ts:2412`.
#[tokio::test]
async fn refuses_an_id_open_on_two_hosts_unless_the_host_id_picks_one() {
    in_time(async {
        let service = two_hosts().await;
        open_on(&service, THREAD, "local", "Pixel_10").await;
        open_on(&service, THREAD, "mac-mini", "Pixel_10").await;
        assert_ambiguous(
            &service
                .locate_session(THREAD, None, "Pixel_10")
                .unwrap_err(),
        );
        let on_mac = service.locate_session(THREAD, Some("mac-mini"), "Pixel_10");
        let on_mac = on_mac.unwrap().unwrap();
        assert_eq!(on_mac["hostId"], "mac-mini");
        assert_eq!(on_mac["deviceId"], "Pixel_10");
    })
    .await;
}

/// `DeviceService.test.ts:2427`.
#[tokio::test]
async fn finds_no_session_for_a_device_this_thread_has_not_opened() {
    in_time(async {
        let service = two_hosts().await;
        assert_eq!(service.locate_session(THREAD, None, "MAC-UDID"), Ok(None));
        open_on(&service, "thread-other", "mac-mini", "MAC-UDID").await;
        for host in [None, Some("local")] {
            assert_eq!(service.locate_session(THREAD, host, "MAC-UDID"), Ok(None));
        }
        assert_eq!(service.sessions_for_thread("thread-other").len(), 1);
        assert!(service.sessions_for_thread(THREAD).is_empty());
    })
    .await;
}

/// `detail` and `action`, which no TypeScript case covers: what the host's commands answer, and
/// one that does not run.
#[tokio::test]
async fn an_action_whose_command_does_not_run_fails_and_a_read_skips_it() {
    in_time(async {
        let mut host = listing_host("local", "This machine", &["Pixel_10"]);
        let mut ready = host.current().await.unwrap();
        ready.run = Arc::new(|_, _, _| {
            Box::pin(async { Err(Box::new(std::io::Error::other("no adb")) as BoxError) })
        });
        host.ensure_ready = Arc::new(move |_| {
            let ready = ready.clone();
            Box::pin(async move { Ok(ready) })
        });
        let service = service_on(on(), [host], None, None).await;
        let detail = service
            .detail(json!({ "deviceId": "Pixel_10" }))
            .await
            .unwrap();
        assert_eq!(detail["hostId"], "local");
        assert_eq!(detail["deviceId"], "Pixel_10");
        assert!(detail["readAt"].is_string() && detail["settings"].is_object());
        let action =
            json!({ "deviceId": "Pixel_10", "type": "setAppearance", "appearance": "dark" });
        let error = service.action(action).await.unwrap_err();
        assert_eq!(error.tag(), "DeviceOperationError");
        assert_eq!(error.0["cause"]["message"], "no adb");
    })
    .await;
}

/// `DeviceService.ts:392` and `:479`, which no TypeScript case covers.
#[tokio::test]
async fn an_unknown_host_and_one_replaced_while_it_starts_are_unavailable() {
    in_time(async {
        let settings = Arc::new(Mutex::new(on()));
        let mut input = settings_input(&settings, []);
        let hosts = Arc::clone(&input.hosts);
        let mut host = listing_host("local", "This machine", &["Pixel_10"]);
        let (start, replaced) = (Arc::clone(&host.ensure_ready), Arc::clone(&hosts));
        host.ensure_ready = Arc::new(move |on_phase| {
            let other = listing_host("local", "This machine", &[]);
            replaced.lock().unwrap().insert("local".to_owned(), other);
            start(on_phase)
        });
        hosts.lock().unwrap().insert("local".to_owned(), host);
        input.hosts = hosts;
        let service = DeviceServiceWithHosts::make(input).await.unwrap();
        let error = service.readiness(Some("gone")).await.err().unwrap();
        assert_eq!(
            error.0,
            json!({
                "_tag": "DeviceHostUnavailableError",
                "hostId": "gone",
                "reason": "Unknown host.",
            })
        );
        let error = service.readiness(None).await.err().unwrap();
        let reason = "Host configuration changed. Retry the operation.";
        assert_eq!(error.0["reason"], reason);
        assert_eq!(error.0["hostLabel"], "This machine");
        assert!(service.readiness(None).await.is_ok());
    })
    .await;
}
