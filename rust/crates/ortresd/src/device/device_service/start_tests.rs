//! `apps/server/src/device/DeviceService.test.ts`: what its cases expect of lines 1–458. The cases
//! themselves call the service's operations, which are in the rest of the file.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use pretty_assertions::assert_eq;

use super::super::device_toolchain::DeviceToolchainInstallError;
use super::super::ssh_device_host::{SshConnectError, SshConnectReason, SshWindowsHostError};
use super::test_hosts::in_time;
use super::*;

const HOST: &str = "local";
const WINDOWS: &str = "Connected over SSH, but this host runs Windows, and SSH device hosts currently need macOS or Linux. To use this machine's devices, run Ortres on it and connect to that environment.";
const NO_NODE: &str =
    "Connected over SSH, but Node is not on this host's PATH for non-interactive SSH commands.";

fn failure(step: &str, cause: Value) -> DeviceHostError {
    DeviceHostError {
        host_id: HOST.to_owned(),
        step: step.to_owned(),
        cause,
    }
}

fn command_error(exit_code: Value, stderr: &str) -> Value {
    json!({
        "_tag": "SshCommandError",
        "command": ["ssh", "private arguments"],
        "exitCode": exit_code,
        "stderr": stderr,
        "message": "private diagnostics",
    })
}

// DeviceService.test.ts:522, the message it expects as `reason` and `detail`.
#[test]
fn reports_ssh_probe_failure_on_a_windows_host() {
    for (name, exit_code, stderr, expected) in [
        ("a Windows host", 1, "private diagnostics", WINDOWS),
        (
            "a Windows host returning 9009",
            9009,
            "private diagnostics",
            WINDOWS,
        ),
        (
            "missing Node on a Windows host with a POSIX shell",
            1,
            "private diagnostics\nNode is missing from the non-interactive SSH PATH",
            NO_NODE,
        ),
    ] {
        let cause = SshWindowsHostError {
            cause: command_error(json!(exit_code), stderr),
        };
        let message = actionable_host_failure(&failure("probe", cause.to_value()));
        assert_eq!(message.as_deref(), Some(expected), "{name}");
    }
}

#[test]
fn reports_other_ssh_probe_failures_without_their_diagnostics() {
    let refused = "Could not connect to this host over SSH.";
    let node = "noise\r\n Node is missing from the non-interactive SSH PATH\r\n";
    for (cause, expected) in [
        (command_error(Value::Null, ""), refused),
        (command_error(json!(0), ""), refused),
        (command_error(json!(255), ""), refused),
        (json!({ "_tag": "SshInvalidTargetError" }), refused),
        (command_error(json!(1), node), NO_NODE),
        (
            command_error(json!(127), node),
            "Connected over SSH, but the device host check failed (exit code 127).",
        ),
    ] {
        let message = actionable_host_failure(&failure("probe", cause));
        assert_eq!(message.as_deref(), Some(expected));
    }
    let connect = SshConnectError {
        reason: SshConnectReason::Resolve,
        target: "mac".to_owned(),
        detail: "unknown host".to_owned(),
        cause: Value::Null,
    };
    assert_eq!(
        actionable_host_failure(&failure("probe", connect.to_value())),
        Some(connect.message())
    );
}

// DeviceService.test.ts:483, the detail it expects.
#[test]
fn names_the_missing_npm_when_device_support_cannot_install() {
    let install = |reason: Option<&str>| {
        let error = DeviceToolchainInstallError {
            tool: "expo-device-hub".to_owned(),
            step: "installing".to_owned(),
            exit_code: None,
            reason: reason.map(str::to_owned),
            cause: None,
        };
        let cause = json!({
            "_tag": "DeviceToolchainInstallError",
            "reason": error.reason,
            "message": error.message(),
        });
        actionable_host_failure(&failure("installing device support", cause))
    };
    let detail = install(Some("npm_not_found")).unwrap();
    assert!(
        detail.contains("npm") && detail.contains("Node.js"),
        "{detail}"
    );
    assert_eq!(install(None), None);
}

// The errors of DeviceService.test.ts:2343 and 2356.
#[test]
fn names_the_hosts_of_a_device_id() {
    let host = |id: &str, label: Option<&str>| DeviceHostName {
        id: id.to_owned(),
        label: label.map(str::to_owned),
    };
    let this_machine = host("local", Some("This machine"));
    let ambiguous = DeviceHostAmbiguousError {
        device_id: "Pixel_10".to_owned(),
        hosts: vec![this_machine.clone(), host("mac-mini", None)],
    };
    assert_eq!(
        ambiguous.to_string(),
        "Device Pixel_10 is on more than one host: This machine, host mac-mini."
    );
    assert_eq!(
        json!(LocateError::Ambiguous(ambiguous)),
        json!({
            "_tag": "DeviceHostAmbiguousError",
            "deviceId": "Pixel_10",
            "hosts": [{ "id": "local", "label": "This machine" }, { "id": "mac-mini" }],
        })
    );
    let elsewhere = DeviceOnOtherHostError {
        device_id: "MAC-UDID".to_owned(),
        host: this_machine,
        hosts: vec![host("mac-mini", Some("Mac Mini"))],
    };
    assert_eq!(
        elsewhere.to_string(),
        "Device MAC-UDID is not on This machine. It is on Mac Mini."
    );
    assert_eq!(
        json!(LocateError::OnOtherHost(elsewhere)),
        json!({
            "_tag": "DeviceOnOtherHostError",
            "deviceId": "MAC-UDID",
            "host": { "id": "local", "label": "This machine" },
            "hosts": [{ "id": "mac-mini", "label": "Mac Mini" }],
        })
    );
}

fn unused<T: 'static>() -> BoxFuture<'static, T> {
    panic!("starting the service does not call this")
}

fn listed_host(id: &str) -> DeviceHost {
    let summary = json!({ "id": id, "kind": "local" });
    DeviceHost {
        id: id.to_owned(),
        label: id.to_owned(),
        summary: Arc::new(move || ready(Ok(summary.clone())).boxed()),
        inspect: None,
        platform_availability: Arc::new(|_| unused()),
        ensure_ready: Arc::new(|_| unused()),
        ensure_agent_ready: Arc::new(|_| unused()),
        current: Arc::new(|| unused()),
        stop_agent: Arc::new(|| unused()),
        stop: Arc::new(|| unused()),
    }
}

fn input(settings: Result<Value, Value>) -> MakeWithHostsInput {
    let hosts = ["mac-mini", "local"].map(|id| (id.to_owned(), listed_host(id)));
    MakeWithHostsInput {
        get_settings: Arc::new(move || ready(settings.clone()).boxed()),
        update_settings: Arc::new(|_| unused()),
        hosts: Arc::new(Mutex::new(hosts.into_iter().collect())),
        test_host: None,
        configure_agent: None,
        install_tool: None,
        launchers: None,
        eas_account: None,
        simlock_identity: None,
        is_without_node: false,
    }
}

#[tokio::test]
async fn starts_with_every_host_and_the_saved_consent() {
    in_time(async {
        for (enabled, status) in [(true, "idle"), (false, "disabled")] {
            let service = make_with_hosts(input(Ok(json!({
                "enableDeviceSupport": enabled,
                "enableAgentDeviceAccess": enabled,
                "deviceOnboardingCompleted": true,
            }))))
            .await
            .unwrap();
            assert_eq!(
                service.state_ref.lock().unwrap().state,
                json!({
                    "supportsHostRetry": true,
                    "supportsToolUpdate": false,
                    "supportsToolInspection": true,
                    "supportsEasHosts": true,
                    "supportsSimlockHosts": true,
                    "hosts": [
                        { "id": "mac-mini", "kind": "local" },
                        { "id": "local", "kind": "local" },
                    ],
                    "hostStatus": status,
                    "hostStatuses": {},
                    "devices": [],
                    "sessions": [],
                    "onboardingCompleted": true,
                    "agentAccessEnabled": enabled,
                    "hubBasePath": "/api/device-hub",
                    "revision": 0,
                })
            );
            let published = service.published_hosts.lock().unwrap();
            assert_eq!(published.keys().collect::<Vec<_>>(), ["mac-mini", "local"]);
        }
    })
    .await;
}

#[tokio::test]
async fn fails_when_the_settings_cannot_be_read() {
    in_time(async {
        let cause = json!({ "_tag": "ServerSettingsError" });
        let failed = make_with_hosts(input(Err(cause.clone()))).await;
        let error = failed.err().unwrap();
        assert_eq!(
            error.downcast_ref::<DeviceError>().unwrap().0,
            json!({
                "_tag": "DeviceOperationError",
                "operation": "settings",
                "reason": "settings_failed",
                "cause": cause,
            })
        );
    })
    .await;
}

#[tokio::test]
async fn probing_and_agent_configuration_fail_unless_given() {
    in_time(async {
        let service = make_with_hosts(input(Ok(json!({})))).await.unwrap();
        let config = SshDeviceHostConfig {
            id: "mac-mini".to_owned(),
            label: "Mac Mini".to_owned(),
            target: "mac".to_owned(),
            identity_file: None,
            port: None,
        };
        assert_eq!(
            (service.test_host)(config).await,
            Err(DeviceError(json!({
                "_tag": "DeviceHostUnavailableError",
                "hostId": "mac-mini",
                "hostLabel": "Mac Mini",
                "reason": "SSH probing is unavailable in this device service.",
            })))
        );
        let endpoint = ConfiguredAgentEndpoint {
            base_url: "http://agent.test".to_owned(),
            token: "test".to_owned(),
            state_dir: None,
        };
        assert_eq!(
            (service.configure_agent)("mac-mini".to_owned(), endpoint, None).await,
            Err(DeviceError(json!({
                "_tag": "DeviceHostUnavailableError",
                "hostId": "mac-mini",
                "reason": "Agent configuration is unavailable in this device service.",
            })))
        );
    })
    .await;
}
