#![allow(dead_code)]
#![allow(clippy::type_complexity)]

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::time::timeout;

type BoxError = Arc<dyn std::error::Error + Send + Sync>;
type RunOutput = (i32, String, String);
type RunFn = Arc<
    dyn Fn(
            &str,
            &[String],
            Option<&Value>,
        ) -> Pin<Box<dyn Future<Output = Result<RunOutput, BoxError>> + Send>>
        + Send
        + Sync,
>;
type HttpClientFn = Arc<
    dyn Fn(
            HttpClientRequest,
        ) -> Pin<Box<dyn Future<Output = Result<HttpClientResponse, BoxError>> + Send>>
        + Send
        + Sync,
>;
type PlatformAvailableFn =
    Arc<dyn Fn(&str) -> Pin<Box<dyn Future<Output = bool> + Send>> + Send + Sync>;

pub const BOOT_TIMEOUT: Duration = Duration::from_secs(180);
pub const SCREENSHOT_TIMEOUT: Duration = Duration::from_secs(20);
// The hub's Android shutdown waits up to 30 s for the emulator to leave adb after the kill.
pub const ANDROID_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(45);
pub const ADB_DEVICES_TIMEOUT: Duration = Duration::from_secs(10);
// Let the hub's 30 s simctl timeout report its cause first.
pub const LIST_TIMEOUT_SECONDS: u64 = 40;
// expo-device-hub 0.19.1 reports a failed simulator listing only as text; its error ids are hashes.
pub const SIMULATOR_LIST_FAILED: &str = r"^\[apple-utils\] (?:Failed to (?:run `xcrun simctl list devices|parse JSON output:|list devices:)|`xcrun simctl list devices --json` did not respond within )";
// The hub passes numeric display IDs that Xcode 26 rejects; iOS 27 needs them for multiple displays.
// expo-device-hub 0.22.1 returns no Android devices when avdmanager fails, before it runs adb.
pub const AVDMANAGER_LIST_FAILED: &str = "[android-utils] Failed to run `avdmanager list avd`";
pub const GETPROP_LINE: &str = r"^\[([^\]]+)\]: \[(.*)\]$";
pub const DEFAULT_DISPLAY_SCREENSHOT: &str = r#"f=$(mktemp -t t3-screenshot) || exit 1
trap 'rm -f "$f"' 0
xcrun simctl io "$1" screenshot --type=png "$f" >/dev/null && base64 -i "$f""#;

pub type DeviceHostId = String;
pub type DevicePlatform = String;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HubDevice {
    pub id: String,
    pub name: String,
    pub version: String,
    pub platform: DevicePlatform,
    pub booted: bool,
    pub physical: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HubDeviceList {
    pub simulators: Vec<HubDevice>,
    pub emulators: Vec<HubDevice>,
    pub errors: Option<Vec<Value>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HubActionResult {
    pub ok: bool,
    pub id: Option<String>,
    pub serial: Option<String>,
    pub error: Option<String>,
    pub errors: Option<Vec<Value>>,
}

fn parse_hub_device(value: &Value) -> Option<HubDevice> {
    let platform = value.get("platform")?.as_str()?;
    if platform != "ios" && platform != "android" {
        return None;
    }
    Some(HubDevice {
        id: value.get("id")?.as_str()?.to_string(),
        name: value.get("name")?.as_str()?.to_string(),
        version: value.get("version")?.as_str()?.to_string(),
        platform: platform.to_string(),
        booted: value.get("booted")?.as_bool()?,
        physical: value.get("physical")?.as_bool()?,
    })
}

fn parse_hub_errors(value: Option<&Value>) -> Option<Option<Vec<Value>>> {
    let Some(value) = value else {
        return Some(None);
    };
    let items = value.as_array()?;
    for item in items {
        let object = item.as_object()?;
        object.get("message")?.as_str()?;
        if let Some(error) = object.get("error")
            && error.as_str().is_none()
        {
            return None;
        }
    }
    Some(Some(items.clone()))
}

fn optional_string(object: &Map<String, Value>, key: &str) -> Option<Option<String>> {
    match object.get(key) {
        None => Some(None),
        Some(Value::String(value)) => Some(Some(value.clone())),
        Some(_) => None,
    }
}

fn parse_hub_device_list(value: &Value) -> Option<HubDeviceList> {
    let object = value.as_object()?;
    let simulators = object
        .get("simulators")?
        .as_array()?
        .iter()
        .map(parse_hub_device)
        .collect::<Option<Vec<_>>>()?;
    let emulators = object
        .get("emulators")?
        .as_array()?
        .iter()
        .map(parse_hub_device)
        .collect::<Option<Vec<_>>>()?;
    let errors = parse_hub_errors(object.get("errors"))?;
    Some(HubDeviceList {
        simulators,
        emulators,
        errors,
    })
}

fn parse_hub_action_result(value: &Value) -> Option<HubActionResult> {
    let object = value.as_object()?;
    let errors = parse_hub_errors(object.get("errors"))?;
    Some(HubActionResult {
        ok: object.get("ok")?.as_bool()?,
        id: optional_string(object, "id")?,
        serial: optional_string(object, "serial")?,
        error: optional_string(object, "error")?,
        errors,
    })
}

fn hub_action_result_json(result: &HubActionResult) -> Value {
    let mut map = Map::new();
    map.insert("ok".to_string(), Value::Bool(result.ok));
    if let Some(id) = &result.id {
        map.insert("id".to_string(), Value::String(id.clone()));
    }
    if let Some(serial) = &result.serial {
        map.insert("serial".to_string(), Value::String(serial.clone()));
    }
    if let Some(error) = &result.error {
        map.insert("error".to_string(), Value::String(error.clone()));
    }
    if let Some(errors) = &result.errors {
        map.insert("errors".to_string(), Value::Array(errors.clone()));
    }
    Value::Object(map)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostDevice {
    pub id: String,
    pub name: String,
    pub version: String,
    pub platform: DevicePlatform,
    pub booted: bool,
    pub physical: bool,
}

impl From<HubDevice> for HostDevice {
    fn from(device: HubDevice) -> Self {
        HostDevice {
            id: device.id,
            name: device.name,
            version: device.version,
            platform: device.platform,
            booted: device.booted,
            physical: device.physical,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct DeviceOperationError {
    pub operation: String,
    pub reason: String,
    pub exit_code: Option<i32>,
    pub cause: Value,
}

impl DeviceOperationError {
    pub fn tag(&self) -> &'static str {
        "DeviceOperationError"
    }
}

impl fmt::Display for DeviceOperationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.operation)
    }
}

impl std::error::Error for DeviceOperationError {}

#[derive(Debug, Clone, PartialEq)]
pub struct DeviceBootError {
    pub host_id: DeviceHostId,
    pub device_id: String,
    pub reason: String,
    pub diagnostics: Option<String>,
    pub cause: Value,
}

impl DeviceBootError {
    pub fn tag(&self) -> &'static str {
        "DeviceBootError"
    }
}

impl fmt::Display for DeviceBootError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.device_id)
    }
}

impl std::error::Error for DeviceBootError {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpClientRequest {
    pub method: String,
    pub url: String,
    pub body: Option<Value>,
    pub bearer_token: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpClientResponse {
    pub status: u16,
    pub body: Vec<u8>,
}

#[derive(Clone)]
pub struct DeviceHostReady {
    pub run: RunFn,
}

#[derive(Clone)]
pub struct DeviceOperations {
    list: Arc<
        dyn Fn() -> Pin<Box<dyn Future<Output = Result<Value, BoxError>> + Send>> + Send + Sync,
    >,
    boot: Arc<
        dyn Fn(HostDevice) -> Pin<Box<dyn Future<Output = Result<String, BoxError>> + Send>>
            + Send
            + Sync,
    >,
    attach: Arc<
        dyn Fn(HostDevice) -> Pin<Box<dyn Future<Output = Result<(), BoxError>> + Send>>
            + Send
            + Sync,
    >,
    shutdown: Arc<
        dyn Fn(HostDevice) -> Pin<Box<dyn Future<Output = Result<(), BoxError>> + Send>>
            + Send
            + Sync,
    >,
    screenshot: Arc<
        dyn Fn(HostDevice) -> Pin<Box<dyn Future<Output = Result<Vec<u8>, BoxError>> + Send>>
            + Send
            + Sync,
    >,
}

impl DeviceOperations {
    pub async fn list(&self) -> Result<Value, BoxError> {
        (self.list)().await
    }

    pub async fn boot(&self, device: &HostDevice) -> Result<String, BoxError> {
        (self.boot)(device.clone()).await
    }

    pub async fn attach(&self, device: &HostDevice) -> Result<(), BoxError> {
        (self.attach)(device.clone()).await
    }

    pub async fn shutdown(&self, device: &HostDevice) -> Result<(), BoxError> {
        (self.shutdown)(device.clone()).await
    }

    pub async fn screenshot(&self, device: &HostDevice) -> Result<Vec<u8>, BoxError> {
        (self.screenshot)(device.clone()).await
    }
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

fn utf16_slice(text: &str, start: usize, end: Option<usize>) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    let start = start.min(units.len());
    let end = end.unwrap_or(units.len()).min(units.len());
    String::from_utf16_lossy(&units[start..end.max(start)])
}

pub fn bound_diagnostics(text: &str) -> String {
    if utf16_len(text) > 2_000 {
        format!("{}…", utf16_slice(text, 0, Some(1_999)))
    } else {
        text.to_string()
    }
}

fn split_lines(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0usize;
    let bytes = text.as_bytes();
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == b'\n' {
            let end = if index > start && bytes[index - 1] == b'\r' {
                index - 1
            } else {
                index
            };
            lines.push(&text[start..end]);
            start = index + 1;
        }
        index += 1;
    }
    lines.push(&text[start..]);
    lines
}

fn is_first_frame(line: &str) -> bool {
    let trimmed_start = line.trim_start();
    trimmed_start.starts_with("at ")
        && line.len() != trimmed_start.len()
        && trimmed_start.len() >= 3
}

pub fn error_head(error: &str) -> String {
    let lines = split_lines(error);
    let first_frame = lines.iter().position(|line| is_first_frame(line));
    let selected: &[&str] = match first_frame {
        Some(index) => &lines[..index],
        None => &lines,
    };
    selected
        .iter()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

pub fn vendor_prefix(platform: &str) -> &'static str {
    if platform == "ios" {
        "/vendor/serve-sim"
    } else {
        "/vendor/serve-emu"
    }
}

pub fn runs_on_xcode26_runtime(version: &str) -> bool {
    let Some(rest) = version.strip_prefix("iOS ") else {
        return false;
    };
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if digits.is_empty() {
        return false;
    }
    digits.parse::<u64>().is_ok_and(|major| major <= 26)
}

fn matches_simulator_list_failed(message: &str) -> bool {
    let Some(rest) = message.strip_prefix("[apple-utils] ") else {
        return false;
    };
    rest.starts_with("Failed to run `xcrun simctl list devices")
        || rest.starts_with("Failed to parse JSON output:")
        || rest.starts_with("Failed to list devices:")
        || rest.starts_with("`xcrun simctl list devices --json` did not respond within ")
}

fn is_emulator_serial(serial: &str) -> bool {
    let Some(rest) = serial.strip_prefix("emulator-") else {
        return false;
    };
    !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit())
}

fn encode_uri_component(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric()
            || matches!(
                byte,
                b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')'
            )
        {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(byte >> 4)]));
            out.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
    }
    out
}

fn base64_decode(text: &str) -> Vec<u8> {
    fn value(byte: u8) -> Option<u8> {
        match byte {
            b'A'..=b'Z' => Some(byte - b'A'),
            b'a'..=b'z' => Some(byte - b'a' + 26),
            b'0'..=b'9' => Some(byte - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    let bytes: Vec<u8> = text
        .bytes()
        .filter(|byte| !byte.is_ascii_whitespace())
        .collect();
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    let mut buffer = 0u32;
    let mut bits = 0u8;
    for byte in bytes {
        if byte == b'=' {
            break;
        }
        let Some(part) = value(byte) else {
            continue;
        };
        buffer = (buffer << 6) | u32::from(part);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buffer >> bits) & 0xFF) as u8);
        }
    }
    out
}

fn post_json(
    path: &str,
    origin: &str,
    body: Map<String, Value>,
    _operation: &str,
) -> HttpClientRequest {
    HttpClientRequest {
        method: "POST".to_string(),
        url: format!("{origin}{path}"),
        body: Some(Value::Object(body)),
        bearer_token: None,
    }
}

fn request_error(operation: &str, cause: &str) -> BoxError {
    Arc::new(DeviceOperationError {
        operation: operation.to_string(),
        reason: "request_failed".to_string(),
        exit_code: None,
        cause: Value::String(cause.to_string()),
    })
}

async fn send_http(
    http: &HttpClientFn,
    token: Option<&str>,
    mut request: HttpClientRequest,
) -> Result<HttpClientResponse, BoxError> {
    if let Some(token) = token {
        request.bearer_token = Some(token.to_string());
    }
    (http)(request).await
}

async fn fetch_json(
    http: &HttpClientFn,
    token: Option<&str>,
    request: HttpClientRequest,
) -> Result<Value, BoxError> {
    let response = send_http(http, token, request).await?;
    if !(200..300).contains(&response.status) {
        return Err(Arc::new(std::io::Error::other(response.status.to_string())));
    }
    serde_json::from_slice(&response.body).map_err(|error| Arc::new(error) as BoxError)
}

async fn hub_json(
    http: &HttpClientFn,
    token: Option<&str>,
    request: HttpClientRequest,
    operation: &str,
    duration: Duration,
) -> Result<Value, BoxError> {
    match timeout(duration, fetch_json(http, token, request)).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(error)) => Err(request_error(operation, &error.to_string())),
        Err(_) => Err(request_error(operation, "timeout")),
    }
}

async fn attach_ios_stream(
    http: &HttpClientFn,
    token: Option<&str>,
    origin: &str,
    udid: &str,
    _operation: &str,
) -> Result<HubActionResult, BoxError> {
    let mut body = Map::new();
    body.insert("udid".to_string(), json!(udid));
    let mut request = post_json(
        &format!("{}/grid/api/start", vendor_prefix("ios")),
        origin,
        body,
        "attach stream",
    );
    request.bearer_token = None;
    let value = hub_json(http, token, request, "attach stream", BOOT_TIMEOUT).await?;
    parse_hub_action_result(&value).ok_or_else(|| request_error("attach stream", "request_failed"))
}

fn parse_getprop_line(line: &str) -> Option<(String, String)> {
    let trimmed = line.trim();
    let rest = trimmed.strip_prefix('[')?;
    let close = rest.find("]: [")?;
    let key = &rest[..close];
    let value_rest = &rest[close + 4..];
    let value = value_rest.strip_suffix(']')?;
    Some((key.to_string(), value.to_string()))
}

fn json_error_text(item: &Value, key: &str) -> Option<String> {
    item.get(key).and_then(Value::as_str).map(str::to_string)
}

async fn list_adb_devices(run: &RunFn) -> Result<Option<Vec<HostDevice>>, BoxError> {
    let listed = run("adb", &["devices".to_string(), "-l".to_string()], None).await?;
    if listed.0 != 0 {
        return Ok(None);
    }
    let serials: Vec<String> = split_lines(&listed.1)
        .into_iter()
        .map(|line| line.trim())
        .filter(|line| !line.is_empty())
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let serial = parts.next()?;
            let state = parts.next()?;
            (state == "device").then_some(serial.to_string())
        })
        .collect();
    let mut devices = Vec::new();
    for serial in serials {
        let getprop = run(
            "adb",
            &[
                "-s".to_string(),
                serial.clone(),
                "shell".to_string(),
                "getprop".to_string(),
            ],
            None,
        )
        .await?;
        let props: HashMap<String, String> = split_lines(&getprop.1)
            .into_iter()
            .filter_map(parse_getprop_line)
            .collect();
        let emulator = props.get("ro.kernel.qemu").map(String::as_str) == Some("1")
            || props.get("ro.boot.qemu").map(String::as_str) == Some("1");
        let avd_name = if emulator {
            let avd = run(
                "adb",
                &[
                    "-s".to_string(),
                    serial.clone(),
                    "emu".to_string(),
                    "avd".to_string(),
                    "name".to_string(),
                ],
                None,
            )
            .await?;
            split_lines(&avd.1)
                .into_iter()
                .map(str::trim)
                .find(|line| !line.is_empty() && *line != "OK" && !line.starts_with("KO"))
                .map(str::to_string)
        } else {
            None
        };
        let model = props.get("ro.product.model");
        let manufacturer = props.get("ro.product.manufacturer");
        let release = props.get("ro.build.version.release");
        let name = if emulator {
            avd_name.unwrap_or_else(|| serial.clone())
        } else if let Some(model) = model {
            let mut parts = Vec::new();
            if let Some(manufacturer) = manufacturer.filter(|value| !value.is_empty()) {
                parts.push(manufacturer.as_str());
            }
            parts.push(model.as_str());
            parts.join(" ")
        } else {
            serial.clone()
        };
        let version = match release.filter(|value| !value.is_empty()) {
            Some(release) => {
                let normalized = if release.bytes().all(|byte| byte.is_ascii_digit()) {
                    format!("{release}.0")
                } else {
                    release.clone()
                };
                format!("{} {}", "Android", normalized)
            }
            None => "Android".to_string(),
        };
        devices.push(HostDevice {
            id: serial,
            name,
            version,
            platform: "android".to_string(),
            booted: true,
            physical: !emulator,
        });
    }
    Ok(Some(devices))
}

fn matches_disk_space(diagnostics: &str) -> bool {
    let lower = diagnostics.to_ascii_lowercase();
    if lower.contains("no space left") {
        return true;
    }
    for needle in ["insufficient", "not enough"] {
        if let Some(index) = lower.find(needle) {
            let rest = &lower[index + needle.len()..];
            if rest.contains("disk") || rest.contains("space") {
                return true;
            }
        }
    }
    false
}

fn matches_timeout(diagnostics: &str) -> bool {
    let lower = diagnostics.to_ascii_lowercase();
    lower.contains("timeout") || lower.contains("time out") || lower.contains("timed out")
}

fn is_coresimulator_missing_plist(error: &Value) -> bool {
    let message = json_error_text(error, "message").unwrap_or_default();
    if !message.starts_with("[apple-utils] Failed to read CoreSimulator plist at ") {
        return false;
    }
    let Some(path) = message.strip_prefix("[apple-utils] Failed to read CoreSimulator plist at ")
    else {
        return false;
    };
    let Some(device_path) = path
        .strip_suffix("device.plist:")
        .and_then(|value| value.strip_suffix('/'))
    else {
        return false;
    };
    let Some((_, tail)) = device_path.split_once("/CoreSimulator/Devices/") else {
        return false;
    };
    if tail.is_empty() || tail.contains('/') {
        return false;
    }
    let detail = json_error_text(error, "error").unwrap_or_default();
    if let Some(index) = detail.find("Error:") {
        let rest = detail[index + "Error:".len()..].trim_start();
        if rest.starts_with("ENOENT:") {
            return true;
        }
    }
    if let Some(index) = detail.find("code:") {
        let rest = detail[index + "code:".len()..].trim_start();
        if rest.starts_with("'ENOENT'") || rest.starts_with("\"ENOENT\"") {
            return true;
        }
    }
    false
}

pub fn make_device_hub_operations(
    host_id: DeviceHostId,
    origin: String,
    token: Option<String>,
    http: HttpClientFn,
    run: RunFn,
    platform_available: PlatformAvailableFn,
) -> DeviceOperations {
    let http_for_list = http.clone();
    let token_for_list = token.clone();
    let origin_for_list = origin.clone();
    let run_for_list = run.clone();
    let platform_for_list = platform_available.clone();

    let list = Arc::new(
        move || -> Pin<Box<dyn Future<Output = Result<Value, BoxError>> + Send>> {
            let http = http_for_list.clone();
            let token = token_for_list.clone();
            let origin = origin_for_list.clone();
            let run = run_for_list.clone();
            let platform_available = platform_for_list.clone();
            Box::pin(async move {
                let request = HttpClientRequest {
                    method: "GET".to_string(),
                    url: format!("{origin}/api/devices"),
                    body: None,
                    bearer_token: None,
                };
                let listed = timeout(
                    Duration::from_secs(LIST_TIMEOUT_SECONDS),
                    fetch_json(&http, token.as_deref(), request),
                )
                .await;
                let hub_list = match listed {
                    Err(_) => {
                        let mut incomplete = Vec::new();
                        for platform in ["ios", "android"] {
                            if (platform_available)(platform).await {
                                incomplete.push(platform);
                            }
                        }
                        let mut result = Map::new();
                        result.insert("devices".to_string(), json!([]));
                        result.insert(
                            "detail".to_string(),
                            json!(format!(
                                "The device hub did not answer within {} seconds.",
                                LIST_TIMEOUT_SECONDS
                            )),
                        );
                        result.insert("incompletePlatforms".to_string(), json!(incomplete));
                        return Ok(Value::Object(result));
                    }
                    Ok(Err(error)) => {
                        return Err(Arc::new(DeviceOperationError {
                            operation: "list".to_string(),
                            reason: "request_failed".to_string(),
                            exit_code: None,
                            cause: Value::String(error.to_string()),
                        }) as BoxError);
                    }
                    Ok(Ok(value)) => match parse_hub_device_list(&value) {
                        Some(list) => list,
                        None => {
                            return Err(Arc::new(DeviceOperationError {
                                operation: "list".to_string(),
                                reason: "request_failed".to_string(),
                                exit_code: None,
                                cause: Value::Null,
                            }) as BoxError);
                        }
                    },
                };
                let mut devices: Vec<HostDevice> = hub_list
                    .simulators
                    .iter()
                    .chain(hub_list.emulators.iter())
                    .map(|device| HostDevice::from(device.clone()))
                    .collect();
                let android_available = (platform_available)("android").await;
                let errors = hub_list.errors.clone().unwrap_or_default();
                let warnings: Vec<&Value> = errors
                    .iter()
                    .filter(|error| {
                        let message = json_error_text(error, "message").unwrap_or_default();
                        let android_noise =
                            !android_available && message.starts_with("[android-utils] ");
                        !android_noise && !is_coresimulator_missing_plist(error)
                    })
                    .collect();
                let mut details: Vec<String> = warnings
                    .iter()
                    .map(|error| {
                        let message = json_error_text(error, "message").unwrap_or_default();
                        let head = error_head(&json_error_text(error, "error").unwrap_or_default());
                        let text = if head.is_empty() {
                            message
                        } else {
                            format!("{message} {head}")
                        };
                        bound_diagnostics(&text)
                    })
                    .collect();
                let mut android_discovery_incomplete = false;
                if android_available {
                    if errors.iter().any(|error| {
                        json_error_text(error, "message")
                            .is_some_and(|message| message.starts_with(AVDMANAGER_LIST_FAILED))
                    }) {
                        match list_adb_devices(&run).await? {
                            None => {
                                android_discovery_incomplete = true;
                                details.push(
                                    "Could not list Android devices (adb devices -l).".to_string(),
                                );
                            }
                            Some(adb_devices) => devices.extend(adb_devices),
                        }
                    }
                    let avds = run("emulator", &["-list-avds".to_string()], None).await?;
                    if avds.0 != 0 {
                        android_discovery_incomplete = true;
                        details.push(format!(
                        "Could not list Android virtual devices (emulator -list-avds, exit code {}). Discovered devices remain available.",
                        avds.0
                    ));
                    }
                    for name in split_lines(if avds.0 == 0 { avds.1.as_str() } else { "" })
                        .into_iter()
                        .map(str::trim)
                        .filter(|line| !line.is_empty())
                    {
                        if !devices
                            .iter()
                            .any(|device| device.platform == "android" && device.name == name)
                        {
                            devices.push(HostDevice {
                                id: name.to_string(),
                                name: name.to_string(),
                                platform: "android".to_string(),
                                version: "Android".to_string(),
                                booted: false,
                                physical: false,
                            });
                        }
                    }
                }
                let simulators_unlisted = hub_list.simulators.is_empty()
                    && errors.iter().any(|error| {
                        json_error_text(error, "message")
                            .is_some_and(|message| matches_simulator_list_failed(&message))
                    });
                let mut result = Map::new();
                result.insert(
                    "devices".to_string(),
                    Value::Array(
                        devices
                            .into_iter()
                            .map(|device| {
                                json!({
                                    "id": device.id,
                                    "name": device.name,
                                    "version": device.version,
                                    "platform": device.platform,
                                    "booted": device.booted,
                                    "physical": device.physical,
                                })
                            })
                            .collect(),
                    ),
                );
                let detail = details.join("\n");
                if !detail.is_empty() {
                    result.insert("detail".to_string(), Value::String(detail));
                }
                result.insert(
                    "androidDiscoveryIncomplete".to_string(),
                    Value::Bool(android_discovery_incomplete),
                );
                if simulators_unlisted {
                    result.insert("incompletePlatforms".to_string(), json!(["ios"]));
                }
                Ok(Value::Object(result))
            })
        },
    );

    let http_for_boot = http.clone();
    let token_for_boot = token.clone();
    let origin_for_boot = origin.clone();
    let host_id_for_boot = host_id.clone();
    let boot = Arc::new(move |device: HostDevice| -> Pin<Box<dyn Future<Output = Result<String, BoxError>> + Send>> {
        let http = http_for_boot.clone();
        let token = token_for_boot.clone();
        let origin = origin_for_boot.clone();
        let host_id = host_id_for_boot.clone();
        Box::pin(async move {
            let mut body = Map::new();
            body.insert("platform".to_string(), json!(device.platform));
            body.insert("id".to_string(), json!(device.id));
            body.insert("name".to_string(), json!(device.name));
            let request = post_json("/api/devices/boot", &origin, body, "boot");
            let value = hub_json(&http, token.as_deref(), request, "boot", BOOT_TIMEOUT).await?;
            let result = match parse_hub_action_result(&value) {
                Some(result) => result,
                None => {
                    return Err(Arc::new(DeviceOperationError {
                        operation: "boot".to_string(),
                        reason: "request_failed".to_string(),
                        exit_code: None,
                        cause: Value::Null,
                    }) as BoxError);
                }
            };
            if !result.ok {
                let mut pieces: Vec<String> = Vec::new();
                if let Some(error) = result.error.as_deref().filter(|text| !text.trim().is_empty()) {
                    pieces.push(error.to_string());
                }
                for error in result.errors.clone().unwrap_or_default() {
                    for key in ["message", "error"] {
                        if let Some(text) = json_error_text(&error, key)
                            && !text.trim().is_empty()
                        {
                            pieces.push(text);
                        }
                    }
                }
                let diagnostics = pieces.join("\n\n");
                let reason = if matches_disk_space(&diagnostics) {
                    "disk_space"
                } else if matches_timeout(&diagnostics) {
                    "timeout"
                } else {
                    "launch_failed"
                };
                let cause = hub_action_result_json(&result);
                return Err(Arc::new(DeviceBootError {
                    host_id: host_id.clone(),
                    device_id: device.id.clone(),
                    reason: reason.to_string(),
                    diagnostics: (!diagnostics.is_empty())
                        .then(|| bound_diagnostics(&diagnostics)),
                    cause,
                }) as BoxError);
            }
            if device.platform == "ios" {
                attach_ios_stream(&http, token.as_deref(), &origin, &device.id, "boot").await?;
            }
            Ok(result
                .serial
                .or(result.id)
                .unwrap_or(device.id))
        })
    });

    let http_for_attach = http.clone();
    let token_for_attach = token.clone();
    let origin_for_attach = origin.clone();
    let attach = Arc::new(
        move |device: HostDevice| -> Pin<Box<dyn Future<Output = Result<(), BoxError>> + Send>> {
            let http = http_for_attach.clone();
            let token = token_for_attach.clone();
            let origin = origin_for_attach.clone();
            Box::pin(async move {
                if device.platform == "ios" {
                    attach_ios_stream(&http, token.as_deref(), &origin, &device.id, "open").await?;
                }
                Ok(())
            })
        },
    );

    let http_for_shutdown = http.clone();
    let token_for_shutdown = token.clone();
    let origin_for_shutdown = origin.clone();
    let run_for_shutdown = run.clone();
    let shutdown = Arc::new(
        move |device: HostDevice| -> Pin<Box<dyn Future<Output = Result<(), BoxError>> + Send>> {
            let http = http_for_shutdown.clone();
            let token = token_for_shutdown.clone();
            let origin = origin_for_shutdown.clone();
            let run = run_for_shutdown.clone();
            Box::pin(async move {
                let post_shutdown =
                    |path: String, body: Map<String, Value>, duration: Option<Duration>| {
                        let http = http.clone();
                        let token = token.clone();
                        let origin = origin.clone();
                        async move {
                            let request = post_json(&path, &origin, body, "shutdown");
                            let value = hub_json(
                                &http,
                                token.as_deref(),
                                request,
                                "shutdown",
                                duration.unwrap_or(Duration::from_secs(15)),
                            )
                            .await?;
                            let result = match parse_hub_action_result(&value) {
                                Some(result) => result,
                                None => {
                                    return Err(Arc::new(DeviceOperationError {
                                        operation: "shutdown".to_string(),
                                        reason: "request_failed".to_string(),
                                        exit_code: None,
                                        cause: Value::Null,
                                    }) as BoxError);
                                }
                            };
                            if result.ok {
                                Ok(())
                            } else {
                                Err(Arc::new(DeviceOperationError {
                                    operation: "shutdown".to_string(),
                                    reason: "hub_rejected".to_string(),
                                    exit_code: None,
                                    cause: hub_action_result_json(&result),
                                }) as BoxError)
                            }
                        }
                    };
                if device.platform == "ios" {
                    let mut body = Map::new();
                    body.insert("udid".to_string(), json!(device.id));
                    let result = post_shutdown(
                        format!("{}/grid/api/shutdown", vendor_prefix("ios")),
                        body,
                        None,
                    )
                    .await;
                    if let Err(cause) = result {
                        let listed = {
                            let request = HttpClientRequest {
                                method: "GET".to_string(),
                                url: format!("{origin}/api/devices"),
                                body: None,
                                bearer_token: None,
                            };
                            timeout(
                                Duration::from_secs(LIST_TIMEOUT_SECONDS),
                                fetch_json(&http, token.as_deref(), request),
                            )
                            .await
                        };
                        let already_off = match listed {
                            Ok(Ok(value)) => parse_hub_device_list(&value)
                                .and_then(|list| {
                                    list.simulators
                                        .into_iter()
                                        .chain(list.emulators)
                                        .find(|candidate| candidate.id == device.id)
                                        .map(|candidate| !candidate.booted)
                                })
                                .unwrap_or(false),
                            _ => false,
                        };
                        if !already_off {
                            return Err(cause);
                        }
                    }
                } else {
                    let mut body = Map::new();
                    body.insert("platform".to_string(), json!(device.platform));
                    body.insert("id".to_string(), json!(device.id));
                    let result = post_shutdown(
                        "/api/devices/shutdown".to_string(),
                        body,
                        Some(ANDROID_SHUTDOWN_TIMEOUT),
                    )
                    .await;
                    if let Err(cause) = result {
                        let exited = if is_emulator_serial(&device.id) {
                            let options =
                                json!({"timeoutMs": ADB_DEVICES_TIMEOUT.as_millis() as u64});
                            match run("adb", &["devices".to_string()], Some(&options)).await {
                                Ok((0, stdout, _)) => !split_lines(&stdout).iter().any(|line| {
                                    line.split_whitespace()
                                        .next()
                                        .is_some_and(|serial| serial == device.id)
                                }),
                                _ => false,
                            }
                        } else {
                            false
                        };
                        if !exited {
                            return Err(cause);
                        }
                    }
                }
                Ok(())
            })
        },
    );

    let http_for_screenshot = http.clone();
    let token_for_screenshot = token.clone();
    let origin_for_screenshot = origin.clone();
    let run_for_screenshot = run.clone();
    let screenshot = Arc::new(move |device: HostDevice| -> Pin<Box<dyn Future<Output = Result<Vec<u8>, BoxError>> + Send>> {
        let http = http_for_screenshot.clone();
        let token = token_for_screenshot.clone();
        let origin = origin_for_screenshot.clone();
        let run = run_for_screenshot.clone();
        Box::pin(async move {
            let url = format!(
                "{origin}{}/api/screenshot?device={}",
                vendor_prefix(&device.platform),
                encode_uri_component(&device.id)
            );
            let request = HttpClientRequest {
                method: "POST".to_string(),
                url,
                body: None,
                bearer_token: None,
            };
            let attempted = timeout(
                SCREENSHOT_TIMEOUT,
                send_http(&http, token.as_deref(), request),
            )
            .await;
            let outcome = match attempted {
                Ok(Ok(response)) if (200..300).contains(&response.status) => {
                    Ok(response.body)
                }
                Ok(Ok(_)) => Err(Arc::new(DeviceOperationError {
                    operation: "screenshot".to_string(),
                    reason: "hub_rejected".to_string(),
                    exit_code: None,
                    cause: Value::Null,
                }) as BoxError),
                Ok(Err(error)) => Err(Arc::new(DeviceOperationError {
                    operation: "screenshot".to_string(),
                    reason: "request_failed".to_string(),
                    exit_code: None,
                    cause: Value::String(error.to_string()),
                }) as BoxError),
                Err(_) => Err(Arc::new(DeviceOperationError {
                    operation: "screenshot".to_string(),
                    reason: "request_failed".to_string(),
                    exit_code: None,
                    cause: Value::String("timeout".to_string()),
                }) as BoxError),
            };
            match outcome {
                Ok(bytes) => Ok(bytes),
                Err(error) => {
                    let hub_rejected = error
                        .downcast_ref::<DeviceOperationError>()
                        .is_some_and(|error| error.reason == "hub_rejected");
                    if device.platform == "ios"
                        && runs_on_xcode26_runtime(&device.version)
                        && hub_rejected
                    {
                        let options = json!({
                            "timeoutMs": SCREENSHOT_TIMEOUT.as_millis() as u64,
                            "maxOutputBytes": 64 * 1024 * 1024,
                        });
                        let capture = run(
                            "sh",
                            &[
                                "-c".to_string(),
                                DEFAULT_DISPLAY_SCREENSHOT.to_string(),
                                "sh".to_string(),
                                device.id.clone(),
                            ],
                            Some(&options),
                        )
                        .await?;
                        if capture.0 != 0 {
                            return Err(Arc::new(DeviceOperationError {
                                operation: "screenshot".to_string(),
                                reason: "command_failed".to_string(),
                                exit_code: Some(capture.0),
                                cause: Value::String(capture.2.trim().to_string()),
                            }) as BoxError);
                        }
                        return Ok(base64_decode(&capture.1));
                    }
                    Err(error)
                }
            }
        })
    });

    let _ = host_id;
    DeviceOperations {
        list,
        boot,
        attach,
        shutdown,
        screenshot,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    type RecordedRequests = Arc<Mutex<Vec<HttpClientRequest>>>;

    fn test_ready(run: RunFn) -> DeviceHostReady {
        DeviceHostReady { run }
    }

    fn hub_device(id: &str, name: &str, platform: &str, booted: bool) -> Value {
        json!({
            "id": id,
            "name": name,
            "version": "18.0",
            "platform": platform,
            "booted": booted,
            "physical": false,
        })
    }

    fn http_client(
        handler: impl Fn(HttpClientRequest) -> (u16, Vec<u8>) + Send + Sync + 'static,
        requests: RecordedRequests,
    ) -> HttpClientFn {
        Arc::new(move |request: HttpClientRequest| {
            requests.lock().unwrap().push(request.clone());
            let (status, body) = handler(request);
            Box::pin(async move { Ok(HttpClientResponse { status, body }) })
        })
    }

    fn platform_available(android: bool, ios: bool) -> PlatformAvailableFn {
        Arc::new(move |platform: &str| {
            let value = if platform == "android" {
                android
            } else if platform == "ios" {
                ios
            } else {
                false
            };
            Box::pin(async move { value })
        })
    }

    #[test]
    fn bounded_diagnostics_keeps_short_text_and_truncates_long_text() {
        assert_eq!(bound_diagnostics("short"), "short");
        let exact = "a".repeat(2_000);
        assert_eq!(bound_diagnostics(&exact), exact);
        let long = format!("{}b", "a".repeat(2_000));
        let bounded = bound_diagnostics(&long);
        assert_eq!(bounded.encode_utf16().count(), 2_000);
        assert!(bounded.ends_with('…'));
        assert_eq!(bounded.chars().filter(|c| *c == 'a').count(), 1_999);
    }

    #[test]
    fn error_head_keeps_only_lines_before_first_stack_frame() {
        let error = "Error: boom\n    at firstFrame (file.js:1:1)\n    at secondFrame";
        assert_eq!(error_head(error), "Error: boom");
        assert_eq!(error_head("plain\n\n  detail  "), "plain detail");
        assert_eq!(error_head("  \n    at onlyFrame (file.js:1:1)"), "");
    }

    #[test]
    fn vendor_prefix_and_xcode_runtime_selection() {
        assert_eq!(vendor_prefix("ios"), "/vendor/serve-sim");
        assert_eq!(vendor_prefix("android"), "/vendor/serve-emu");
        assert!(runs_on_xcode26_runtime("iOS 26.4"));
        assert!(runs_on_xcode26_runtime("iOS 17"));
        assert!(!runs_on_xcode26_runtime("iOS 27.0"));
        assert!(!runs_on_xcode26_runtime("Android 14"));
        assert!(!runs_on_xcode26_runtime("iOS beta"));
        assert_eq!(
            encode_uri_component("emulator-5554 /x"),
            "emulator-5554%20%2Fx"
        );
        assert_eq!(base64_decode("aGVsbG8="), b"hello");
    }

    #[test]
    fn getprop_lines_and_failure_matchers() {
        assert_eq!(
            parse_getprop_line("[ro.kernel.qemu]: [1]"),
            Some(("ro.kernel.qemu".to_string(), "1".to_string()))
        );
        assert_eq!(parse_getprop_line("not a property"), None);
        assert!(matches_simulator_list_failed(
            "[apple-utils] Failed to list devices: oops"
        ));
        assert!(matches_simulator_list_failed(
            "[apple-utils] Failed to run `xcrun simctl list devices --json` with exit code 1"
        ));
        assert!(matches_simulator_list_failed(
            "[apple-utils] `xcrun simctl list devices --json` did not respond within 30s"
        ));
        assert!(!matches_simulator_list_failed(
            "[android-utils] Failed to run `avdmanager list avd`"
        ));
        assert!(is_emulator_serial("emulator-5554"));
        assert!(!is_emulator_serial("emulator-"));
        assert!(!is_emulator_serial("R5CT1234"));
        assert!(matches_disk_space("insufficient disk space"));
        assert!(matches_disk_space("not enough space"));
        assert!(matches_disk_space("No space left on device"));
        assert!(!matches_disk_space("permission denied"));
        assert!(matches_timeout("timed out after 10s"));
        assert!(matches_timeout("request timeout"));
        assert!(!matches_timeout("launch failed"));
    }

    #[test]
    fn core_simulator_missing_plist_filter_matches_only_missing_plist() {
        let missing = json!({
            "message": "[apple-utils] Failed to read CoreSimulator plist at /Users/me/Library/Developer/CoreSimulator/Devices/ABC/device.plist:",
            "error": "Error: ENOENT: no such file or directory"
        });
        assert!(is_coresimulator_missing_plist(&missing));
        let code_form = json!({
            "message": "[apple-utils] Failed to read CoreSimulator plist at /tmp/CoreSimulator/Devices/1/device.plist:",
            "error": "oops code: 'ENOENT' foo"
        });
        assert!(is_coresimulator_missing_plist(&code_form));
        let other = json!({
            "message": "[apple-utils] Failed to read CoreSimulator plist at /tmp/CoreSimulator/Devices/1/device.plist:",
            "error": "Error: EACCES: permission denied"
        });
        assert!(!is_coresimulator_missing_plist(&other));
        let nested = json!({
            "message": "[apple-utils] Failed to read CoreSimulator plist at /tmp/CoreSimulator/Devices/nested/1/device.plist:",
            "error": "Error: ENOENT: missing"
        });
        assert!(!is_coresimulator_missing_plist(&nested));
    }

    #[tokio::test]
    async fn list_adb_devices_selects_devices_and_builds_emulator_and_physical_names() {
        let run: RunFn = Arc::new(|command: &str, args: &[String], _options: Option<&Value>| {
            let command = command.to_string();
            let args = args.to_vec();
            Box::pin(async move {
                assert_eq!(command, "adb");
                let joined = args.join(" ");
                let output = match joined.as_str() {
                    "devices -l" => {
                        "List of devices attached\nemulator-5554 device product:sdk\nR5CT1234 device product:shiba\n"
                    }
                    "-s emulator-5554 shell getprop" => {
                        "[ro.kernel.qemu]: [1]\n[ro.product.model]: [Emu]\n[ro.product.manufacturer]: [Google]\n[ro.build.version.release]: [14]\n"
                    }
                    "-s emulator-5554 emu avd name" => "OK\nPixel_8_API34\n",
                    "-s R5CT1234 shell getprop" => {
                        "[ro.kernel.qemu]: [0]\n[ro.product.model]: [Pixel 8]\n[ro.product.manufacturer]: [Google]\n[ro.build.version.release]: [14Q]\n"
                    }
                    other => return Err(request_error("adb", &format!("unexpected {other}"))),
                };
                Ok((0, output.to_string(), String::new()))
            })
        });
        let devices = list_adb_devices(&run).await.unwrap().unwrap();
        assert_eq!(
            devices,
            vec![
                HostDevice {
                    id: "emulator-5554".to_string(),
                    name: "Pixel_8_API34".to_string(),
                    platform: "android".to_string(),
                    version: "Android 14.0".to_string(),
                    booted: true,
                    physical: false,
                },
                HostDevice {
                    id: "R5CT1234".to_string(),
                    name: "Google Pixel 8".to_string(),
                    platform: "android".to_string(),
                    version: "Android 14Q".to_string(),
                    booted: true,
                    physical: true,
                },
            ]
        );
    }

    #[tokio::test]
    async fn list_adb_devices_returns_none_when_adb_devices_fails() {
        let run: RunFn = Arc::new(
            |_command: &str, _args: &[String], _options: Option<&Value>| {
                Box::pin(async move { Ok((1, String::new(), String::new())) })
            },
        );
        assert_eq!(list_adb_devices(&run).await.unwrap(), None);
    }

    #[tokio::test]
    async fn list_combines_hub_devices_filters_noise_and_adds_avds() {
        let requests: RecordedRequests = Arc::new(Mutex::new(Vec::new()));
        let list_body = json!({
            "simulators": [hub_device("SIM-1", "iPhone 16", "ios", true)],
            "emulators": [hub_device("emu-1", "Pixel", "android", false)],
            "errors": [
                {"message": "[android-utils] Failed to run `avdmanager list avd`"},
                {"message": "[android-utils] noise"},
                {
                    "message": "[apple-utils] Failed to read CoreSimulator plist at /tmp/CoreSimulator/Devices/1/device.plist:",
                    "error": "Error: ENOENT: missing"
                },
                {
                    "message": "[apple-utils] Warning",
                    "error": "Something broke\n    at frame (x.js:1:1)\n    at other"
                }
            ]
        });
        let http = http_client(
            move |_request| (200, serde_json::to_vec(&list_body).unwrap()),
            requests.clone(),
        );
        let run: RunFn = Arc::new(|command: &str, args: &[String], _options: Option<&Value>| {
            let command = command.to_string();
            let args = args.to_vec();
            Box::pin(async move {
                if command == "emulator" && args == ["-list-avds"] {
                    return Ok((0, "Pixel_9\nPixel\n".to_string(), String::new()));
                }
                if command == "adb" && args == ["devices", "-l"] {
                    return Ok((0, "List of devices attached\n".to_string(), String::new()));
                }
                Err(request_error("run", "unexpected"))
            })
        });
        let operations = make_device_hub_operations(
            "local".to_string(),
            "http://hub".to_string(),
            Some("token".to_string()),
            http,
            run,
            platform_available(true, true),
        );
        let listed = operations.list().await.unwrap();
        let devices = listed["devices"].as_array().unwrap();
        assert_eq!(devices.len(), 3);
        assert_eq!(devices[2]["name"], json!("Pixel_9"));
        assert_eq!(devices[2]["booted"], json!(false));
        assert_eq!(listed["androidDiscoveryIncomplete"], json!(false));
        let detail = listed["detail"].as_str().unwrap();
        assert_eq!(
            detail,
            "[android-utils] Failed to run `avdmanager list avd`\n[android-utils] noise\n[apple-utils] Warning Something broke"
        );
        let requests = requests.lock().unwrap();
        assert_eq!(requests[0].url, "http://hub/api/devices");
        assert_eq!(requests[0].bearer_token.as_deref(), Some("token"));
    }

    #[tokio::test]
    async fn list_marks_android_discovery_incomplete_when_emulator_avd_listing_fails() {
        let requests: RecordedRequests = Arc::new(Mutex::new(Vec::new()));
        let list_body = json!({
            "simulators": [hub_device("SIM-1", "iPhone 16", "ios", true)],
            "emulators": [],
            "errors": []
        });
        let http = http_client(
            move |_request| (200, serde_json::to_vec(&list_body).unwrap()),
            requests,
        );
        let run: RunFn = Arc::new(
            |_command: &str, _args: &[String], _options: Option<&Value>| {
                Box::pin(async move { Ok((2, String::new(), String::new())) })
            },
        );
        let operations = make_device_hub_operations(
            "local".to_string(),
            "http://hub".to_string(),
            None,
            http,
            run,
            platform_available(true, false),
        );
        let listed = operations.list().await.unwrap();
        assert_eq!(listed["androidDiscoveryIncomplete"], json!(true));
        assert_eq!(
            listed["detail"],
            json!(
                "Could not list Android virtual devices (emulator -list-avds, exit code 2). Discovered devices remain available."
            )
        );
    }

    #[tokio::test]
    async fn list_falls_back_to_adb_when_avdmanager_fails_and_reports_unlisted_simulators() {
        let requests: RecordedRequests = Arc::new(Mutex::new(Vec::new()));
        let list_body = json!({
            "simulators": [],
            "emulators": [],
            "errors": [
                {"message": AVDMANAGER_LIST_FAILED},
                {"message": "[apple-utils] Failed to parse JSON output: bad"}
            ]
        });
        let http = http_client(
            move |_request| (200, serde_json::to_vec(&list_body).unwrap()),
            requests,
        );
        let run: RunFn = Arc::new(|command: &str, args: &[String], _options: Option<&Value>| {
            let command = command.to_string();
            let args = args.to_vec();
            Box::pin(async move {
                if command == "adb" && args == ["devices", "-l"] {
                    return Ok((0, "List of devices attached\n".to_string(), String::new()));
                }
                if command == "emulator" && args == ["-list-avds"] {
                    return Ok((0, String::new(), String::new()));
                }
                Err(request_error("run", "unexpected"))
            })
        });
        let operations = make_device_hub_operations(
            "local".to_string(),
            "http://hub".to_string(),
            None,
            http,
            run,
            platform_available(true, true),
        );
        let listed = operations.list().await.unwrap();
        assert_eq!(listed["incompletePlatforms"], json!(["ios"]));
        assert_eq!(listed["devices"], json!([]));
    }

    #[tokio::test]
    async fn boot_reports_disk_timeout_and_launch_failures_with_bounded_diagnostics() {
        async fn boot_error_for(message: String) -> DeviceBootError {
            let requests: RecordedRequests = Arc::new(Mutex::new(Vec::new()));
            let body = json!({
                "ok": false,
                "error": message,
                "errors": [{"message": "detail", "error": "inner"}]
            });
            let http = http_client(
                move |_request| (200, serde_json::to_vec(&body).unwrap()),
                requests,
            );
            let run: RunFn = Arc::new(
                |_command: &str, _args: &[String], _options: Option<&Value>| {
                    Box::pin(async move { Ok((0, String::new(), String::new())) })
                },
            );
            let operations = make_device_hub_operations(
                "host-1".to_string(),
                "http://hub".to_string(),
                None,
                http,
                run,
                platform_available(true, true),
            );
            let device = HostDevice {
                id: "dev-1".to_string(),
                name: "Device".to_string(),
                version: "1".to_string(),
                platform: "android".to_string(),
                booted: false,
                physical: false,
            };
            let error = operations.boot(&device).await.expect_err("boot fails");
            error.downcast_ref::<DeviceBootError>().unwrap().clone()
        }
        let disk = boot_error_for("No space left on device".to_string()).await;
        assert_eq!(disk.reason, "disk_space");
        assert_eq!(disk.host_id, "host-1");
        assert_eq!(disk.device_id, "dev-1");
        assert_eq!(
            disk.diagnostics.as_deref(),
            Some("No space left on device\n\ndetail\n\ninner")
        );
        let timeout_error = boot_error_for("timed out waiting".to_string()).await;
        assert_eq!(timeout_error.reason, "timeout");
        let launch = boot_error_for("boom".to_string()).await;
        assert_eq!(launch.reason, "launch_failed");
    }

    #[tokio::test]
    async fn boot_attaches_ios_stream_and_returns_serial_or_id() {
        let requests: RecordedRequests = Arc::new(Mutex::new(Vec::new()));
        let http = http_client(
            move |request| {
                if request.url.ends_with("/api/devices/boot") {
                    (200, br#"{"ok":true,"serial":"emulator-5554"}"#.to_vec())
                } else {
                    (200, br#"{"ok":true,"id":"SIM-1"}"#.to_vec())
                }
            },
            requests.clone(),
        );
        let run: RunFn = Arc::new(
            |_command: &str, _args: &[String], _options: Option<&Value>| {
                Box::pin(async move { Ok((0, String::new(), String::new())) })
            },
        );
        let operations = make_device_hub_operations(
            "local".to_string(),
            "http://hub".to_string(),
            None,
            http,
            run,
            platform_available(true, true),
        );
        let ios = HostDevice {
            id: "SIM-1".to_string(),
            name: "iPhone".to_string(),
            version: "18".to_string(),
            platform: "ios".to_string(),
            booted: false,
            physical: false,
        };
        let serial = operations.boot(&ios).await.unwrap();
        assert_eq!(serial, "emulator-5554");
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 2);
        assert_eq!(
            requests[1].url,
            "http://hub/vendor/serve-sim/grid/api/start"
        );
    }

    #[tokio::test]
    async fn attach_is_immediate_for_android_and_posts_grid_start_for_ios() {
        let requests: RecordedRequests = Arc::new(Mutex::new(Vec::new()));
        let http = http_client(
            move |_request| (200, br#"{"ok":true}"#.to_vec()),
            requests.clone(),
        );
        let run: RunFn = Arc::new(
            |_command: &str, _args: &[String], _options: Option<&Value>| {
                Box::pin(async move { Ok((0, String::new(), String::new())) })
            },
        );
        let operations = make_device_hub_operations(
            "local".to_string(),
            "http://hub".to_string(),
            None,
            http,
            run,
            platform_available(true, true),
        );
        let android = HostDevice {
            id: "emu".to_string(),
            name: "Pixel".to_string(),
            version: "14".to_string(),
            platform: "android".to_string(),
            booted: true,
            physical: false,
        };
        operations.attach(&android).await.unwrap();
        assert!(requests.lock().unwrap().is_empty());
        let ios = HostDevice {
            platform: "ios".to_string(),
            id: "SIM-1".to_string(),
            ..android
        };
        operations.attach(&ios).await.unwrap();
        assert_eq!(requests.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn shutdown_accepts_android_emulator_that_left_adb_and_rejects_still_listed_emulator() {
        let requests: RecordedRequests = Arc::new(Mutex::new(Vec::new()));
        let http = http_client(
            move |_request| (200, br#"{"ok":false,"error":"rejected"}"#.to_vec()),
            requests,
        );
        let listed = Arc::new(Mutex::new(true));
        let listed_for_run = listed.clone();
        let run: RunFn = Arc::new(
            move |_command: &str, _args: &[String], _options: Option<&Value>| {
                let listed = listed_for_run.clone();
                Box::pin(async move {
                    let value = if *listed.lock().unwrap() {
                        "List of devices attached\nemulator-5554 device\n"
                    } else {
                        "List of devices attached\n"
                    };
                    Ok((0, value.to_string(), String::new()))
                })
            },
        );
        let operations = make_device_hub_operations(
            "local".to_string(),
            "http://hub".to_string(),
            None,
            http,
            run,
            platform_available(true, true),
        );
        let device = HostDevice {
            id: "emulator-5554".to_string(),
            name: "Pixel".to_string(),
            version: "14".to_string(),
            platform: "android".to_string(),
            booted: true,
            physical: false,
        };
        let error = operations
            .shutdown(&device)
            .await
            .expect_err("still listed");
        let operation_error = error.downcast_ref::<DeviceOperationError>().unwrap();
        assert_eq!(operation_error.reason, "hub_rejected");
        *listed.lock().unwrap() = false;
        operations.shutdown(&device).await.unwrap();
    }

    #[tokio::test]
    async fn screenshot_uses_xcode26_fallback_when_hub_rejects_ios_capture() {
        let requests: RecordedRequests = Arc::new(Mutex::new(Vec::new()));
        let http = http_client(move |_request| (500, Vec::new()), requests.clone());
        let run: RunFn = Arc::new(|command: &str, args: &[String], options: Option<&Value>| {
            let command = command.to_string();
            let args = args.to_vec();
            let options = options.cloned();
            Box::pin(async move {
                assert_eq!(command, "sh");
                assert_eq!(args[0], "-c");
                assert_eq!(args[1], DEFAULT_DISPLAY_SCREENSHOT);
                assert_eq!(args[2], "sh");
                assert_eq!(args[3], "SIM-1");
                assert!(options.unwrap()["maxOutputBytes"].as_u64().unwrap() == 64 * 1024 * 1024);
                Ok((0, "aGVsbG8=".to_string(), String::new()))
            })
        });
        let operations = make_device_hub_operations(
            "local".to_string(),
            "http://hub".to_string(),
            None,
            http,
            run,
            platform_available(true, true),
        );
        let device = HostDevice {
            id: "SIM-1".to_string(),
            name: "iPhone".to_string(),
            version: "iOS 26.1".to_string(),
            platform: "ios".to_string(),
            booted: true,
            physical: false,
        };
        assert_eq!(operations.screenshot(&device).await.unwrap(), b"hello");
        let request = requests.lock().unwrap().remove(0);
        assert_eq!(
            request.url,
            "http://hub/vendor/serve-sim/api/screenshot?device=SIM-1"
        );
    }

    #[tokio::test]
    async fn screenshot_returns_hub_bytes_and_reports_failed_default_capture() {
        let requests: RecordedRequests = Arc::new(Mutex::new(Vec::new()));
        let http = http_client(move |_request| (200, b"png-bytes".to_vec()), requests);
        let run: RunFn = Arc::new(
            |_command: &str, _args: &[String], _options: Option<&Value>| {
                Box::pin(async move { Ok((1, String::new(), "command boom".to_string())) })
            },
        );
        let operations = make_device_hub_operations(
            "local".to_string(),
            "http://hub".to_string(),
            None,
            http,
            run,
            platform_available(true, true),
        );
        let device = HostDevice {
            id: "SIM-1".to_string(),
            name: "iPhone".to_string(),
            version: "iOS 27".to_string(),
            platform: "ios".to_string(),
            booted: true,
            physical: false,
        };
        assert_eq!(operations.screenshot(&device).await.unwrap(), b"png-bytes");
    }

    #[test]
    fn hub_device_parser_rejects_unknown_platforms_and_invalid_fields() {
        let base = json!({
            "id": "SIM-1",
            "name": "iPhone 16",
            "version": "18.0",
            "platform": "ios",
            "booted": true,
            "physical": false,
        });
        assert!(parse_hub_device(&base).is_some());
        let mut android = base.clone();
        android["platform"] = json!("android");
        assert_eq!(parse_hub_device(&android).unwrap().platform, "android");
        let mut windows = base.clone();
        windows["platform"] = json!("windows");
        assert_eq!(parse_hub_device(&windows), None);
        let mut missing_name = base.clone();
        missing_name.as_object_mut().unwrap().remove("name");
        assert_eq!(parse_hub_device(&missing_name), None);
        let mut bad_booted = base;
        bad_booted["booted"] = json!("yes");
        assert_eq!(parse_hub_device(&bad_booted), None);
    }

    #[test]
    fn hub_device_list_parser_validates_errors_structure() {
        let base = json!({
            "simulators": [hub_device("SIM-1", "iPhone 16", "ios", true)],
            "emulators": [],
        });
        let parsed = parse_hub_device_list(&base).unwrap();
        assert_eq!(parsed.errors, None);
        let mut with_valid_error = base.clone();
        with_valid_error["errors"] = json!([
            {"message": "warning"},
            {"message": "warning with detail", "error": "stack"}
        ]);
        assert_eq!(
            parse_hub_device_list(&with_valid_error)
                .unwrap()
                .errors
                .unwrap()
                .len(),
            2
        );
        for invalid_errors in [
            json!("not-an-array"),
            json!({}),
            json!([42]),
            json!([{"error": "missing message"}]),
            json!([{"message": 7}]),
            json!([{"message": "null error", "error": null}]),
            json!([{"message": "numeric error", "error": 1}]),
        ] {
            let mut invalid = base.clone();
            invalid["errors"] = invalid_errors;
            assert_eq!(parse_hub_device_list(&invalid), None);
        }
        let mut bad_platform = base;
        bad_platform["simulators"] = json!([{
            "id": "W-1",
            "name": "Windows",
            "version": "1",
            "platform": "windows",
            "booted": true,
            "physical": false,
        }]);
        assert_eq!(parse_hub_device_list(&bad_platform), None);
    }

    #[test]
    fn hub_action_result_parser_validates_optional_fields_and_errors() {
        assert_eq!(
            parse_hub_action_result(&json!({"ok": true})),
            Some(HubActionResult {
                ok: true,
                id: None,
                serial: None,
                error: None,
                errors: None,
            })
        );
        assert_eq!(
            parse_hub_action_result(&json!({
                "ok": false,
                "id": "id-1",
                "serial": "serial-1",
                "error": "failed",
                "errors": [{"message": "m", "error": "e"}],
            })),
            Some(HubActionResult {
                ok: false,
                id: Some("id-1".to_string()),
                serial: Some("serial-1".to_string()),
                error: Some("failed".to_string()),
                errors: Some(vec![json!({"message": "m", "error": "e"})]),
            })
        );
        for invalid in [
            json!({"ok": "true"}),
            json!({"ok": true, "id": null}),
            json!({"ok": true, "serial": 1}),
            json!({"ok": true, "error": null}),
            json!({"ok": true, "errors": "not-an-array"}),
            json!({"ok": true, "errors": [{"message": 1}]}),
            json!({"ok": true, "errors": [{"message": "m", "error": 1}]}),
        ] {
            assert_eq!(parse_hub_action_result(&invalid), None, "{invalid}");
        }
    }
}
