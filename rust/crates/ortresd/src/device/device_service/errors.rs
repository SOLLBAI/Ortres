//! The errors of the device hosts as the `DeviceError`s `DeviceService.ts` answers with.

use ortres_shared::node_runtime::{
    NodeRuntimeFeature, NodeRuntimeUnavailableError, node_runtime_unavailable_message,
};
use serde_json::{Value, json};

use super::probe_errors::defect;
use super::{BoxError, DeviceError, actionable_host_failure, text};
use crate::device::device_host::{
    AgentDeviceStartError, DeviceHost, DeviceHostError, DeviceHostTimeoutError,
};
use crate::device::{agent_device_target, device_hub_operations, eas_device_host};

impl DeviceError {
    /// `DeviceOperationError`.
    pub fn operation(operation: &str, reason: &str, cause: Value) -> Self {
        Self(json!({
            "_tag": "DeviceOperationError",
            "operation": operation,
            "reason": reason,
            "cause": cause,
        }))
    }

    /// `DeviceNotFoundError`.
    pub fn not_found(host_id: &str, device_id: &str) -> Self {
        Self(json!({
            "_tag": "DeviceNotFoundError",
            "hostId": host_id,
            "deviceId": device_id,
        }))
    }

    /// `DevicePlatformUnavailableError`.
    pub fn platform_unavailable(host_id: &str, platform: &str, reason: &str) -> Self {
        Self(json!({
            "_tag": "DevicePlatformUnavailableError",
            "hostId": host_id,
            "platform": platform,
            "reason": reason,
        }))
    }

    /// The error's `message` (`packages/contracts/src/device.ts`).
    pub fn message(&self) -> String {
        let field = |key: &str| text(&self.0, key).unwrap_or_default();
        let (host_id, device_id) = (field("hostId"), field("deviceId"));
        let (operation, reason) = (field("operation"), field("reason"));
        match self.tag() {
            "DeviceHostUnavailableError" => {
                let label = text(&self.0, "hostLabel").map(str::to_owned);
                let label = label.unwrap_or_else(|| format!("Device host {host_id}"));
                format!("{label} is unavailable: {reason}")
            }
            "DevicePlatformUnavailableError" => {
                let platform = field("platform");
                format!("{platform} devices are unavailable on host {host_id}: {reason}")
            }
            "DeviceNotFoundError" => {
                format!("Device {device_id} was not found on host {host_id}.")
            }
            "DeviceBootError" => {
                let explanation = match reason {
                    "disk_space" => "There is not enough free disk space on its device host.",
                    "timeout" => "The device did not become ready in time.",
                    _ => "The simulator or emulator could not start.",
                };
                let summary = format!("Device {device_id} failed to boot: {explanation}");
                match field("diagnostics") {
                    "" => format!(
                        "{summary} The device host sent no details. Try again or open another device; if it keeps failing, check the device on that host."
                    ),
                    diagnostics => format!("{summary}\n\n{diagnostics}"),
                }
            }
            "DeviceActionUnavailableError" if reason == "helper_missing" => format!(
                "Device {operation} requires a helper missing from this install. Set up device support again."
            ),
            "DeviceActionUnavailableError" => {
                let platform = field("platform");
                format!("Device {operation} is not supported on {platform}.")
            }
            _ => {
                let explanation = match reason {
                    "command_failed" => {
                        let exit_code = self.0.get("exitCode").filter(|code| !code.is_null());
                        let exit = exit_code.map(|code| format!(" (exit code {code})"));
                        format!("The device command failed{}.", exit.unwrap_or_default())
                    }
                    "invalid_payload" => "The device request could not be encoded.".to_owned(),
                    "settings_failed" => "Could not read or save device settings.".to_owned(),
                    "hub_rejected" => "The device hub could not complete the request.".to_owned(),
                    "package_manager_missing" => "Device support needs npm, which is not on the Ortres server's PATH. Install npm (it comes with Node.js from nodejs.org), restart Ortres, then retry.".to_owned(),
                    _ => "Could not communicate with device support. Try refreshing devices."
                        .to_owned(),
                };
                format!("Device {operation} failed: {explanation}")
            }
        }
    }

    /// What a failed host's status shows: the reason alone when the host is unavailable.
    pub(super) fn status_detail(&self) -> String {
        match (self.tag(), text(&self.0, "reason")) {
            ("DeviceHostUnavailableError", Some(reason)) => reason.to_owned(),
            _ => self.message(),
        }
    }
}

/// The error of an operation on a ready host. `operation` names it when the host failed with an
/// error that is none of `DeviceError`'s.
pub(super) fn device_error(operation: &str, error: &BoxError) -> DeviceError {
    if let Some(error) = error.downcast_ref::<DeviceError>() {
        return error.clone();
    }
    if let Some(error) = error.downcast_ref::<device_hub_operations::DeviceOperationError>() {
        let cause = defect(&error.cause);
        let mut encoded = DeviceError::operation(&error.operation, &error.reason, cause);
        if let Some(exit_code) = error.exit_code {
            encoded.0["exitCode"] = json!(exit_code);
        }
        return encoded;
    }
    if let Some(error) = error.downcast_ref::<device_hub_operations::DeviceBootError>() {
        let mut encoded = json!({
            "_tag": "DeviceBootError",
            "hostId": error.host_id,
            "deviceId": error.device_id,
            "reason": error.reason,
            "cause": defect(&error.cause),
        });
        if let Some(diagnostics) = &error.diagnostics {
            encoded["diagnostics"] = json!(diagnostics);
        }
        return DeviceError(encoded);
    }
    if let Some(error) = error.downcast_ref::<agent_device_target::DeviceOperationError>() {
        return DeviceError::operation(&error.operation, &error.reason, json!(error.cause));
    }
    if let Some(error) = error.downcast_ref::<eas_device_host::DeviceHostUnavailableError>() {
        let cause = error.cause.as_ref().map(|cause| json!(cause));
        let label = Some(error.host_label.as_str());
        return DeviceError::host_unavailable(&error.host_id, label, &error.reason, cause);
    }
    if let Some(error) = error.downcast_ref::<eas_device_host::DeviceBootError>() {
        return DeviceError(json!({
            "_tag": "DeviceBootError",
            "hostId": error.host_id,
            "deviceId": error.device_id,
            "reason": error.reason,
            "cause": error.cause,
        }));
    }
    let cause = json!({ "name": "Error", "message": error.to_string() });
    DeviceError::operation(operation, "request_failed", cause)
}

/// Why `ensureReady` or `ensureAgentReady` failed.
pub(super) struct HostFailure {
    /// The host status' detail.
    pub detail: String,
    pub error: DeviceError,
}

pub(super) fn host_failure(host: &DeviceHost, error: &BoxError) -> HostFailure {
    let message = error.to_string();
    let named = |name: &str, cause: Option<Value>| {
        let mut encoded = json!({ "name": name, "message": message });
        if let Some(cause) = cause {
            encoded["cause"] = cause;
        }
        encoded
    };
    let (detail, reason, cause) = if let Some(error) = error.downcast_ref::<DeviceHostError>() {
        let actionable = actionable_host_failure(error);
        let step = &error.step;
        let reason = actionable.clone();
        let reason = reason.unwrap_or_else(|| format!("Device support failed during {step}."));
        let cause = named("DeviceHostError", Some(defect(&error.cause)));
        // An empty message counts as none for the detail.
        let detail = actionable.filter(|detail| !detail.is_empty());
        (detail.unwrap_or_else(|| message.clone()), reason, cause)
    } else if let Some(error) = error.downcast_ref::<NodeRuntimeUnavailableError>() {
        let source = error.cause.as_ref();
        let source = source.map(|cause| json!({ "name": "Error", "message": cause.to_string() }));
        let cause = named("NodeRuntimeUnavailableError", source);
        let reason = node_runtime_unavailable_message(NodeRuntimeFeature::LocalDeviceSupport);
        (message.clone(), reason, cause)
    } else if let Some(error) = error.downcast_ref::<DeviceHostTimeoutError>() {
        let timeout_ms = error.timeout_ms;
        let reason = format!("Agent tools did not start within {timeout_ms} ms.");
        (
            message.clone(),
            reason,
            named("DeviceHostTimeoutError", None),
        )
    } else if let Some(error) = error.downcast_ref::<AgentDeviceStartError>() {
        let cause = named("AgentDeviceStartError", Some(defect(&error.cause)));
        (message.clone(), message.clone(), cause)
    } else {
        let error = device_error("start device support", error);
        let detail = error.status_detail();
        return HostFailure { detail, error };
    };
    let label = Some(host.label.as_str());
    HostFailure {
        detail,
        error: DeviceError::host_unavailable(&host.id, label, &reason, Some(cause)),
    }
}
