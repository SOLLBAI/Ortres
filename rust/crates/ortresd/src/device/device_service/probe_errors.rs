//! How a failed SSH probe reaches the client: `DeviceService.ts` lines 1408–1425.

use serde_json::{Value, json};

use super::{
    DeviceError, is_ssh_command_error, is_ssh_connect_error, is_ssh_windows_host_error,
    ssh_probe_failure_message, text,
};
use crate::device::device_host::DeviceHostError;
use crate::device::ssh_device_host::SshDeviceHostConfig;

/// `Schema.Defect` for an error kept as JSON, encoded already or not: its name, message and cause.
pub(super) fn defect(error: &Value) -> Value {
    let Some(message) = text(error, "message") else {
        return error.clone();
    };
    let name = text(error, "_tag").or_else(|| text(error, "name"));
    let name = name.unwrap_or("Error");
    let mut encoded = json!({ "name": name, "message": message });
    if let Some(cause) = error.get("cause") {
        encoded["cause"] = defect(cause);
    }
    encoded
}

/// The `DeviceError` of a probe of `host` that failed with `error`.
pub fn probe_error(host: &SshDeviceHostConfig, error: &DeviceHostError) -> DeviceError {
    let cause = json!({
        "name": "DeviceHostError",
        "message": error.message(),
        "cause": defect(&error.cause),
    });
    let is_ssh = is_ssh_command_error(&error.cause)
        || is_ssh_connect_error(&error.cause)
        || is_ssh_windows_host_error(&error.cause);
    if is_ssh {
        let reason = ssh_probe_failure_message(error);
        return DeviceError::host_unavailable(&host.id, Some(&host.label), &reason, Some(cause));
    }
    DeviceError(json!({
        "_tag": "DeviceOperationError",
        "operation": "probe host",
        "reason": "request_failed",
        "cause": cause,
    }))
}
