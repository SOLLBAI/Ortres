//! The device methods: clients' `device.*` and `subscribeDeviceState`, as `apps/server/src/ws.ts`
//! answers them, and Node's `internal.devices.*`, which are its `DeviceService`
//! (`apps/server/src/ortresd/OrtresdDevices.ts`).
//!
//! A client's request goes to Node while the service has not started, and comes back from there as
//! an internal one, which waits and says why there is no service. An internal request is never handed
//! back: Node has no service.

use std::sync::Arc;

use futures::stream::StreamExt as _;
use ortres_protocol::Failure;
use rusqlite::{Connection, OptionalExtension as _};
use serde_json::{Map, Value, json};

use super::closing::DeviceServiceWithHosts;
use super::live::{DEVICES, Devices};
use super::make::state_stream;
use super::ready::items;
use super::{DeviceError, DeviceReadiness, DeviceService as _, LocateError, text};
use crate::auth_utils::base64_url_encode;
use crate::device::device_host::{DeviceHostReady, DeviceOpenContext};
use crate::device::ssh_device_host::SshDeviceHostConfig;
use crate::device_eas_account::is_optional_host_id;
use crate::methods::{HandBack, hand_back_because, is_untrimmed};
use crate::node_calls::ChunkStream;

pub const DEVICE_CONFIGURE: &str = "device.configure";
pub const DEVICE_LIST: &str = "device.list";
pub const DEVICE_OPEN: &str = "device.open";
pub const DEVICE_CLOSE: &str = "device.close";
pub const DEVICE_SHUTDOWN: &str = "device.shutdown";
pub const DEVICE_DETAIL: &str = "device.detail";
pub const DEVICE_ACTION: &str = "device.action";
pub const SUBSCRIBE_DEVICE_STATE: &str = "subscribeDeviceState";

const READ: &str = "orchestration:read";
const OPERATE: &str = "orchestration:operate";

/// Each method and its scope; [`list_scope`] is what `device.list` can need besides.
pub const UNARY: [(&str, &str); 7] = [
    (DEVICE_CONFIGURE, "settings:write"),
    (DEVICE_LIST, READ),
    (DEVICE_OPEN, OPERATE),
    (DEVICE_CLOSE, OPERATE),
    (DEVICE_SHUTDOWN, OPERATE),
    (DEVICE_DETAIL, READ),
    (DEVICE_ACTION, OPERATE),
];

pub const INTERNAL_SETTINGS: &str = "internal.devices.settings";
pub const INTERNAL_STREAM: &str = "internal.devices.stream";
/// `DeviceService`'s methods, and `upstream` of a ready host.
pub const INTERNAL_UNARY: [&str; 25] = [
    INTERNAL_SETTINGS,
    "internal.devices.testHost",
    "internal.devices.easAccount",
    "internal.devices.simlockIdentity",
    "internal.devices.agentTarget",
    "internal.devices.agentLauncher",
    "internal.devices.state",
    "internal.devices.configure",
    "internal.devices.list",
    "internal.devices.updateTool",
    "internal.devices.inspect",
    "internal.devices.retryHost",
    "internal.devices.open",
    "internal.devices.close",
    "internal.devices.shutdown",
    "internal.devices.detail",
    "internal.devices.action",
    "internal.devices.screenshot",
    "internal.devices.locateDevice",
    "internal.devices.locateSession",
    "internal.devices.readiness",
    "internal.devices.readinessIfSupported",
    "internal.devices.agentReadinessIfSupported",
    "internal.devices.currentReadiness",
    "internal.devices.upstream",
];

/// `requiredScopeForDeviceList`, which `inspectOnly` does without.
pub fn list_scope(payload: &Value) -> &'static str {
    let changes = payload.get("updateTool").is_some()
        || (payload.get("retryHostId").is_some()
            && payload.get("inspectOnly") != Some(&json!(true)));
    if changes { OPERATE } else { READ }
}

/// The encoded `DeviceServiceState`: a client from before Expo or Simlock hosts refuses a state
/// whose `hosts` holds one.
pub fn state_to_wire(mut state: Value) -> Value {
    let of_kind = |kinds: &[&str]| -> Vec<Value> {
        let hosts = items(&state, "hosts").iter();
        hosts
            .filter(|host| text(host, "kind").is_some_and(|kind| kinds.contains(&kind)))
            .cloned()
            .collect()
    };
    let (hosts, eas) = (of_kind(&["local", "ssh"]), of_kind(&["eas"]));
    let simlock = of_kind(&["simlock"]);
    state["hosts"] = json!(hosts);
    state["easHosts"] = json!(eas);
    state["simlockHosts"] = json!(simlock);
    state
}

type Fields<'a> = &'a Map<String, Value>;

/// `TrimmedNonEmptyString` of at most `max` characters, when it decodes to itself.
fn is_text(value: Option<&Value>, max: usize) -> bool {
    value.and_then(Value::as_str).is_some_and(|text| {
        !text.is_empty() && is_untrimmed(text) && text.encode_utf16().count() <= max
    })
}

fn is_optional(value: Option<&Value>, check: impl Fn(&Value) -> bool) -> bool {
    value.is_none_or(check)
}

fn is_one_of(value: Option<&Value>, known: &[&str]) -> bool {
    value
        .and_then(Value::as_str)
        .is_some_and(|value| known.contains(&value))
}

fn is_host_id(fields: Fields<'_>, key: &str) -> bool {
    let id = fields.get(key);
    is_optional_host_id(id) && is_optional(id, |id| id.as_str().is_some_and(is_untrimmed))
}

fn is_device_id(fields: Fields<'_>) -> bool {
    is_text(fields.get("deviceId"), 256)
}

fn is_app_id(fields: Fields<'_>) -> bool {
    is_text(fields.get("appId"), usize::MAX)
}

const PLATFORMS: [&str; 2] = ["ios", "android"];

fn is_action(fields: Fields<'_>) -> bool {
    let value = |known: &[&str]| is_one_of(fields.get("value"), known);
    let degrees = |key: &str, most: f64| {
        let degrees = fields.get(key).and_then(Value::as_f64);
        degrees.is_some_and(|degrees| (-most..=most).contains(&degrees))
    };
    match fields.get("type").and_then(Value::as_str) {
        Some("setAppearance") => value(&["light", "dark"]),
        Some("setTextSize") => value(&["small", "default", "large", "extra-large"]),
        Some("setToggle") => {
            let settings = [
                "reduceMotion",
                "increaseContrast",
                "reduceTransparency",
                "showBorders",
                "voiceOver",
                "networkEnabled",
            ];
            is_one_of(fields.get("setting"), &settings)
                && fields.get("value").is_some_and(Value::is_boolean)
        }
        Some("setLiquidGlass") => value(&["clear", "tinted"]),
        Some("setColorFilter") => {
            value(&["none", "grayscale", "red-green", "green-red", "blue-yellow"])
        }
        Some("setOrientation") => value(&[
            "portrait",
            "landscape_left",
            "portrait_upside_down",
            "landscape_right",
        ]),
        Some("setLocation") => degrees("latitude", 90.0) && degrees("longitude", 180.0),
        Some("clearLocation" | "shake") => true,
        Some("setPermission") => {
            let permissions = [
                "camera",
                "microphone",
                "photos",
                "contacts",
                "calendar",
                "reminders",
                "location",
                "notifications",
                "motion",
                "media-library",
                "faceid",
            ];
            is_app_id(fields)
                && is_one_of(fields.get("permission"), &permissions)
                && is_one_of(fields.get("decision"), &["grant", "revoke", "reset"])
        }
        Some("openUrl") => is_text(fields.get("url"), usize::MAX),
        Some("launchApp" | "terminateApp") => is_app_id(fields),
        Some("sendPush") => {
            let payload = fields.get("payload");
            is_app_id(fields) && payload.is_some_and(|push| push.is_string() || push.is_object())
        }
        _ => false,
    }
}

/// Whether Rust answers `payload`; what its schema would refuse or rewrite goes to Node.
pub fn is_valid_input(tag: &str, payload: &Value) -> bool {
    let Some(fields) = payload.as_object() else {
        return false;
    };
    let is_flag = |key: &str| is_optional(fields.get(key), Value::is_boolean);
    let is_thread = is_text(fields.get("threadId"), usize::MAX);
    let is_platform = is_one_of(fields.get("platform"), &PLATFORMS);
    match tag {
        DEVICE_CONFIGURE => ["enabled", "agentAccessEnabled", "onboardingCompleted"]
            .into_iter()
            .all(is_flag),
        DEVICE_LIST => {
            let is_tool = |tool: &Value| is_one_of(Some(tool), &["hub", "agent"]);
            is_optional(fields.get("updateTool"), is_tool)
                && is_flag("inspectOnly")
                && is_host_id(fields, "retryHostId")
        }
        DEVICE_OPEN => {
            is_thread
                && is_host_id(fields, "hostId")
                && is_device_id(fields)
                && is_platform
                && is_flag("boot")
        }
        DEVICE_CLOSE => {
            is_thread
                && is_host_id(fields, "hostId")
                && (!fields.contains_key("deviceId") || is_device_id(fields))
                && is_flag("shutdown")
        }
        DEVICE_SHUTDOWN => is_host_id(fields, "hostId") && is_device_id(fields) && is_platform,
        DEVICE_DETAIL => is_host_id(fields, "hostId") && is_device_id(fields),
        DEVICE_ACTION => is_host_id(fields, "hostId") && is_device_id(fields) && is_action(fields),
        SUBSCRIBE_DEVICE_STATE => true,
        _ => false,
    }
}

fn failed(error: DeviceError) -> Failure {
    Failure::Fail(error.0)
}

fn state_answer(state: Result<Value, DeviceError>) -> Result<Value, Failure> {
    state.map(state_to_wire).map_err(failed)
}

/// `threadWorkspaceRoot`: the directory a thread works in. `None` when it cannot be read, and
/// `Some(None)` when the thread or its project is gone.
pub fn thread_workspace_root(connection: &Connection, thread_id: &str) -> Option<Option<String>> {
    let shell = ortres_store::shell_snapshot::get_thread_shell(connection, thread_id)?;
    let Some(shell) = shell else {
        return Some(None);
    };
    let worktree = text(&shell, "worktreePath").filter(|path| !path.is_empty());
    if let Some(worktree) = worktree {
        return Some(Some(worktree.to_owned()));
    }
    let project_id = text(&shell, "projectId")?;
    let sql = "SELECT workspace_root FROM projection_projects
        WHERE deleted_at IS NULL AND project_id = ?1";
    let root = connection.query_row(sql, [project_id], |row| row.get(0));
    root.optional().ok()
}

async fn open_context(
    db: Arc<crate::db::Store>,
    payload: &Value,
) -> Result<DeviceOpenContext, Failure> {
    let thread_id = text(payload, "threadId").unwrap_or_default().to_owned();
    let read = move || db.read(|connection| thread_workspace_root(connection, &thread_id));
    let read = tokio::task::spawn_blocking(read).await;
    let workspace_root = read.ok().flatten();
    let workspace_root = workspace_root.ok_or_else(|| hand_back_because(HandBack::Db))?;
    Ok(DeviceOpenContext { workspace_root })
}

async fn list(service: &DeviceServiceWithHosts, payload: &Value) -> Result<Value, Failure> {
    let update_tool = text(payload, "updateTool");
    if payload.get("inspectOnly") == Some(&json!(true)) && update_tool.is_none() {
        return Ok(state_to_wire(service.inspect().await));
    }
    state_answer(match (update_tool, text(payload, "retryHostId")) {
        (Some(tool), _) => service.update_tool(tool).await,
        (None, Some(host_id)) => service.retry_host(host_id).await,
        (None, None) => service.list().await,
    })
}

/// The methods Node's service passes on as clients send them.
async fn operate(
    service: &DeviceServiceWithHosts,
    method: &str,
    payload: Value,
) -> Result<Value, Failure> {
    match method {
        "configure" => state_answer(service.configure(payload).await),
        "close" => service
            .close(payload)
            .await
            .map(|()| Value::Null)
            .map_err(failed),
        "shutdown" => {
            let shutdown = service.shutdown(payload).await;
            shutdown.map(|()| Value::Null).map_err(failed)
        }
        "detail" => service.detail(payload).await.map_err(failed),
        "action" => service.action(payload).await.map_err(failed),
        _ => Err(Failure::Die(json!(format!(
            "Unknown device method {method}"
        )))),
    }
}

/// Answers a client's `tag`, whose `payload` [`is_valid_input`].
pub async fn answer(
    tag: &str,
    payload: Value,
    db: Arc<crate::db::Store>,
) -> Result<Value, Failure> {
    let service = DEVICES.get().and_then(|devices| devices.current());
    let service = service.ok_or_else(|| hand_back_because(HandBack::Unsupported))?;
    answer_with(&service, tag, payload, db).await
}

async fn answer_with(
    service: &DeviceServiceWithHosts,
    tag: &str,
    payload: Value,
    db: Arc<crate::db::Store>,
) -> Result<Value, Failure> {
    match tag {
        DEVICE_LIST => list(service, &payload).await,
        DEVICE_OPEN => {
            let context = open_context(db, &payload).await?;
            service.open(payload, Some(context)).await.map_err(failed)
        }
        _ => {
            let method = tag.strip_prefix("device.").unwrap_or(tag);
            operate(service, method, payload).await
        }
    }
}

fn states(service: &DeviceServiceWithHosts) -> ChunkStream {
    let states = state_stream(service);
    states.map(|state| Ok(vec![state_to_wire(state)])).boxed()
}

fn failed_stream(failure: Failure) -> ChunkStream {
    futures::stream::iter([Err(failure)]).boxed()
}

/// `subscribeDeviceState`.
pub fn subscribe() -> ChunkStream {
    match DEVICES.get().and_then(|devices| devices.current()) {
        Some(service) => states(&service),
        None => failed_stream(hand_back_because(HandBack::Unsupported)),
    }
}

fn not_set_up() -> Failure {
    Failure::Die(json!("Device support is not set up yet"))
}

/// `internal.devices.stream`: as `subscribeDeviceState`, and why there is no service until there is.
pub fn internal_stream() -> ChunkStream {
    match DEVICES.get() {
        Some(devices) => follow(Arc::clone(devices)),
        None => failed_stream(not_set_up()),
    }
}

fn follow(devices: Arc<Devices>) -> ChunkStream {
    let states = async move {
        if let Ok(service) = devices.started().await {
            return states(&service);
        }
        let unavailable = state_to_wire(devices.unavailable_state());
        let started = async move {
            match devices.when_started().await {
                Some(service) => states(&service),
                None => futures::stream::empty().boxed(),
            }
        };
        futures::stream::iter([Ok(vec![unavailable])])
            .chain(futures::stream::once(started).flatten())
            .boxed()
    };
    futures::stream::once(states).flatten().boxed()
}

/// Answers `internal.devices.*`, all but the stream.
pub async fn answer_internal(tag: &str, payload: Value) -> Result<Value, Failure> {
    let devices = DEVICES.get().ok_or_else(not_set_up)?;
    answer_node(devices, tag, payload).await
}

/// `device.testHost` without Node: the service knows this machine too, and words every failure.
pub async fn test_host(payload: Value) -> Result<Value, Failure> {
    answer_internal("internal.devices.testHost", payload).await
}

/// `device.easAccount` and `device.simlockIdentity` without Node: the service reads a token from a
/// secret provider too, and words every failure.
pub async fn check_sign_in(tag: &str, payload: Value) -> Result<Value, Failure> {
    let method = tag.strip_prefix("device.").unwrap_or(tag);
    answer_internal(&format!("internal.devices.{method}"), payload).await
}

/// Where the hub proxy sends requests for a ready host.
fn hub_access(host_id: &str, ready: &DeviceHostReady) -> Value {
    let mut hub = json!({ "origin": ready.hub.origin });
    if let Some(token) = &ready.hub.token {
        hub["token"] = json!(token);
    }
    json!({ "hostId": host_id, "hub": hub, "routes": ready.upstream.is_some() })
}

fn access(readiness: &DeviceReadiness) -> Value {
    hub_access(&readiness.host_id, &readiness.ready)
}

fn located(found: Result<Option<Value>, LocateError>) -> Result<Value, Failure> {
    let found = found.map_err(|error| Failure::Fail(json!(error)))?;
    Ok(found.unwrap_or_default())
}

/// The query of a proxied request, in its order and with the names it repeats.
fn search_of(payload: &Value) -> Vec<(String, String)> {
    let search = items(payload, "search").iter();
    search
        .filter_map(|pair| {
            let (name, value) = (pair.get(0)?.as_str()?, pair.get(1)?.as_str()?);
            Some((name.to_owned(), value.to_owned()))
        })
        .collect()
}

async fn upstream(service: &DeviceServiceWithHosts, payload: &Value) -> Result<Value, Failure> {
    let ready = service.current_readiness(text(payload, "hostId")).await;
    let Some(ready) = ready.map(|readiness| readiness.ready) else {
        return Ok(Value::Null);
    };
    let search = search_of(payload);
    let path = text(payload, "path").unwrap_or_default();
    match ready.upstream(path, search).await {
        Some(Ok(Some(upstream))) => Ok(json!({
            "url": upstream.url,
            "headers": upstream.headers,
            "protocols": upstream.protocols,
        })),
        Some(Ok(None)) | None => Ok(Value::Null),
        Some(Err(error)) => Err(Failure::Die(json!(error.to_string()))),
    }
}

async fn answer_node(devices: &Arc<Devices>, tag: &str, payload: Value) -> Result<Value, Failure> {
    if tag == INTERNAL_SETTINGS {
        let received = devices.receive_settings(&payload).await;
        return received
            .map(|()| Value::Null)
            .map_err(|message| Failure::Die(json!(message)));
    }
    let method = tag.strip_prefix("internal.devices.").unwrap_or(tag);
    match devices.started().await {
        Ok(service) => answer_service(&service, method, payload).await,
        Err(error) => without_service(devices, method, error),
    }
}

/// `method` while no service runs, which has nothing open.
fn without_service(devices: &Devices, method: &str, error: DeviceError) -> Result<Value, Failure> {
    let refused = |tag: &str| {
        Err(Failure::Fail(
            json!({ "_tag": tag, "reason": devices.reason() }),
        ))
    };
    match method {
        "easAccount" => refused("DeviceEasAccountError"),
        "simlockIdentity" => refused("DeviceSimlockIdentityError"),
        "state" | "inspect" => Ok(state_to_wire(devices.unavailable_state())),
        "locateDevice" | "locateSession" | "currentReadiness" | "upstream" => Ok(Value::Null),
        "readinessIfSupported" | "agentReadinessIfSupported" if !devices.is_enabled() => {
            Ok(Value::Null)
        }
        _ => Err(failed(error)),
    }
}

/// `DeviceService`'s `method`.
async fn answer_service(
    service: &DeviceServiceWithHosts,
    method: &str,
    payload: Value,
) -> Result<Value, Failure> {
    let host_id = text(&payload, "hostId");
    let field = |key: &str| text(&payload, key).unwrap_or_default();
    let device_id = field("deviceId");
    match method {
        "testHost" => {
            let config = serde_json::from_value::<SshDeviceHostConfig>(payload.clone());
            let config = config.map_err(|error| Failure::Die(json!(error.to_string())))?;
            service.test_host(config).await.map_err(failed)
        }
        "easAccount" => service.eas_account(payload).await.map_err(Failure::Fail),
        "simlockIdentity" => service
            .simlock_identity(payload)
            .await
            .map_err(Failure::Fail),
        "agentTarget" => {
            let target = service.agent_target(field("threadId"), field("hostId"), device_id);
            let target = target.await.map_err(failed)?;
            let mut answer = json!({
                "agentDeviceId": target.agent_device_id,
                "session": target.session,
                "args": target.args,
            });
            if let Some(directory) = target.install_directory {
                answer["installDirectory"] = json!(directory);
            }
            Ok(answer)
        }
        "agentLauncher" => {
            let args = items(&payload, "targetArgs").iter();
            let args: Vec<String> = args
                .filter_map(|arg| arg.as_str().map(str::to_owned))
                .collect();
            let launcher =
                service.agent_launcher(field("threadId"), field("hostId"), device_id, &args);
            launcher
                .await
                .map(|launcher| json!(launcher))
                .map_err(failed)
        }
        "state" => Ok(state_to_wire(service.state())),
        "list" => state_answer(service.list().await),
        "updateTool" => state_answer(service.update_tool(field("tool")).await),
        "inspect" => Ok(state_to_wire(service.inspect().await)),
        "retryHost" => state_answer(service.retry_host(field("hostId")).await),
        "open" => {
            let context = payload.get("context").filter(|context| context.is_object());
            let context = context.map(|context| DeviceOpenContext {
                workspace_root: text(context, "workspaceRoot").map(str::to_owned),
            });
            let input = payload["input"].clone();
            service.open(input, context).await.map_err(failed)
        }
        "screenshot" => {
            let shot = service.screenshot(host_id, device_id).await;
            let shot = shot.map_err(failed)?;
            Ok(json!({ "device": shot.device, "png": base64_url_encode(shot.png) }))
        }
        "locateDevice" => located(service.locate_device(host_id, device_id)),
        "locateSession" => located(service.locate_session(field("threadId"), host_id, device_id)),
        "readiness" => {
            let readiness = service.readiness(host_id).await;
            readiness.map(|ready| access(&ready)).map_err(failed)
        }
        "readinessIfSupported" => {
            let readiness = service.readiness_if_supported(host_id).await;
            let readiness = readiness.map_err(failed)?;
            Ok(json!(readiness.as_ref().map(access)))
        }
        "agentReadinessIfSupported" => {
            let readiness = service.agent_readiness_if_supported(host_id).await;
            let readiness = readiness.map_err(failed)?;
            Ok(json!(readiness.map(|agent| access(&agent.readiness))))
        }
        "currentReadiness" => {
            let readiness = service.current_readiness(host_id).await;
            Ok(json!(readiness.as_ref().map(access)))
        }
        "upstream" => upstream(service, &payload).await,
        method => operate(service, method, payload.clone()).await,
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "rpc_tests.rs"]
mod tests;
