//! Port of `apps/server/src/mcp/toolkits/device/handlers.ts`, over the device service of this
//! process.

use std::sync::Arc;

use futures::FutureExt as _;
use futures::future::BoxFuture;
use ortres_protocol::Failure;
use ortres_shared::js_json::stringify;
use serde_json::{Map, Value, json};

use crate::auth_utils::base64_url_decode;
use crate::db::Store;
use crate::device::device_service::DeviceError;
use crate::device::device_service::rpc::{answer_internal, thread_workspace_root};
use crate::mcp::mcp_invocation_context::{
    McpCapability, McpInvocationScope, OrchestratorMcpFailure, require_thread_mcp_capability,
};
use crate::mcp::mcp_tool_access::{Access, check_here};
use crate::mcp::thread_access::ThreadAccessReads;
use crate::mcp::tool_handler::{ToolCall, ToolHandler, ToolOutcome};
use crate::mcp::toolkits::thread::handlers::{Arguments, detached, id};

const LOCAL_HOST_ID: &str = "local";
const LOCAL_HOST_LABEL: &str = "This machine";
const UNANSWERED: &str = "Device support did not answer. Try again.";
const ACCESS_OFF: &str = "Agent device access is turned off for this environment. Ask the user to turn on the Device hub and Agent device access in Settings > Integrations > Devices; it applies when the agent session next starts, such as in a new thread.";
const SUPPORT_OFF: &str = "Device support is off. Ask the user to enable it in the Device panel before installing or starting device tools.";
const NOT_READY: &str = "Agent device access requires enabled device support, agent access, and an available simulator platform on this host.";
const CLOSED_MEANWHILE: &str = "The device was closed while device_open was preparing it. Call device_open again only if you still need it.";

const REJECTED_HINT: &str =
    " Call device_list to check the device state, and device_open if it needs to be reopened.";

/// What the tools use of the device service: its `internal.devices.*` methods, as Node calls them.
pub trait DeviceCalls: Send + Sync {
    fn call(&self, method: &str, payload: Value) -> BoxFuture<'_, Result<Value, Failure>>;

    /// `threadWorkspaceRoot`: `None` also when it cannot be read.
    fn workspace_root(&self, thread_id: &str) -> BoxFuture<'_, Option<String>>;
}

struct Live {
    store: Option<Arc<Store>>,
}

impl DeviceCalls for Live {
    fn call(&self, method: &str, payload: Value) -> BoxFuture<'_, Result<Value, Failure>> {
        let tag = format!("internal.devices.{method}");
        async move { answer_internal(&tag, payload).await }.boxed()
    }

    fn workspace_root(&self, thread_id: &str) -> BoxFuture<'_, Option<String>> {
        let thread_id = thread_id.to_owned();
        async move {
            let store = Arc::clone(self.store.as_ref()?);
            let read = move || store.read(|database| thread_workspace_root(database, &thread_id));
            tokio::task::spawn_blocking(read).await.ok()??
        }
        .boxed()
    }
}

pub fn handler(tool: &str) -> Option<ToolHandler> {
    let handler: ToolHandler = match tool {
        "device_list" => |call| start(call, Tool::List).boxed(),
        "device_open" => |call| start(call, Tool::Open).boxed(),
        "device_screenshot" => |call| start(call, Tool::Screenshot).boxed(),
        "device_close" => |call| start(call, Tool::Close).boxed(),
        _ => return None,
    };
    Some(handler)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tool {
    List,
    Open,
    Screenshot,
    Close,
}

impl Tool {
    fn declared(self) -> &'static [&'static str] {
        match self {
            Self::List => &["hostId"],
            Self::Open => &["deviceId", "platform", "hostId"],
            Self::Screenshot => &["deviceId", "hostId"],
            Self::Close => &["deviceId", "hostId", "shutdown"],
        }
    }

    fn access(self) -> Access<'static> {
        match self {
            Self::List | Self::Screenshot => Access::ReadsAsCaller,
            Self::Open | Self::Close => Access::ActsAsCaller,
        }
    }
}

struct Input {
    device_id: Option<String>,
    platform: Option<String>,
    host_id: Option<String>,
    shutdown: Option<bool>,
}

fn short_id(max: usize) -> impl FnOnce(&Value) -> Option<String> {
    move |value| id(value).filter(|id| id.encode_utf16().count() <= max)
}

/// `None` for what Node would refuse or rewrite.
fn decode(tool: Tool, arguments: &Map<String, Value>) -> Option<Input> {
    let declared = tool.declared();
    if !arguments.keys().all(|key| declared.contains(&key.as_str())) {
        return None;
    }
    let arguments = Arguments(arguments);
    let host_id = if tool == Tool::List {
        arguments.optional("hostId", |value| value.as_str().map(str::to_owned))?
    } else {
        arguments.optional("hostId", short_id(128))?
    };
    Some(Input {
        device_id: arguments.optional("deviceId", short_id(256))?,
        platform: arguments.optional("platform", |value| {
            let platform = value.as_str()?;
            matches!(platform, "ios" | "android").then(|| platform.to_owned())
        })?,
        host_id,
        shutdown: arguments.optional("shutdown", Value::as_bool)?,
    })
}

async fn start(call: ToolCall, tool: Tool) -> ToolOutcome {
    let Some(input) = decode(tool, &call.arguments) else {
        return ToolOutcome::DeferredTool;
    };
    let Some(running) = call.host.threads() else {
        return ToolOutcome::DeferredTool;
    };
    let live = Live {
        store: call.host.services.store.clone(),
    };
    let work = async move {
        let threads = running.runtime.threads.as_ref();
        run(&live, threads, &call.scope, tool, &input).await
    };
    // A device is not left half opened when the caller goes away.
    if matches!(tool, Tool::Open | Tool::Close) {
        detached(work).await
    } else {
        work.await
    }
}

/// [`start`] over other device calls and thread reads, for `ortresd model-text`.
#[cfg(debug_assertions)]
pub async fn call_over<T: ThreadAccessReads + ?Sized>(
    name: &str,
    calls: &dyn DeviceCalls,
    threads: &T,
    scope: &McpInvocationScope,
    arguments: &Map<String, Value>,
) -> Option<ToolOutcome> {
    let tool = match name {
        "device_list" => Tool::List,
        "device_open" => Tool::Open,
        "device_screenshot" => Tool::Screenshot,
        "device_close" => Tool::Close,
        _ => return None,
    };
    Some(match decode(tool, arguments) {
        Some(input) => run(calls, threads, scope, tool, &input).await,
        None => ToolOutcome::DeferredTool,
    })
}

/// Why a call has no result.
enum Stop {
    /// `DeviceToolUnavailableError`.
    Refused(String),
    Denied(OrchestratorMcpFailure),
    Device(DeviceError),
    Defect,
}

impl From<OrchestratorMcpFailure> for Stop {
    fn from(failure: OrchestratorMcpFailure) -> Self {
        Self::Denied(failure)
    }
}

fn refused(reason: impl Into<String>) -> Stop {
    Stop::Refused(reason.into())
}

async fn run<T: ThreadAccessReads + ?Sized>(
    calls: &dyn DeviceCalls,
    threads: &T,
    scope: &McpInvocationScope,
    tool: Tool,
    input: &Input,
) -> ToolOutcome {
    match answer(calls, threads, scope, tool, input).await {
        Ok(outcome) => outcome,
        Err(Stop::Defect) => ToolOutcome::Defect,
        Err(stop) if tool == Tool::Screenshot => image_failure(&stop),
        Err(Stop::Refused(message)) => ToolOutcome::ErrorText(message),
        Err(Stop::Denied(failure)) => ToolOutcome::ErrorText(failure.message),
        Err(Stop::Device(error)) => ToolOutcome::ErrorText(error.message()),
    }
}

/// `imageToolFailure` of McpHttpServer.ts, with the text `registerDeviceScreenshot` gives it.
fn image_failure(stop: &Stop) -> ToolOutcome {
    let (tag, message) = match stop {
        Stop::Refused(message) => ("DeviceToolUnavailableError", message.clone()),
        Stop::Denied(failure) => ("OrchestratorMcpFailure", failure.message.clone()),
        Stop::Device(error) => {
            let mut message = error.message();
            if error.tag() == "DeviceOperationError"
                && text(&error.0, "reason") == Some("hub_rejected")
            {
                message += REJECTED_HINT;
            }
            (error.tag(), message)
        }
        Stop::Defect => return ToolOutcome::Defect,
    };
    tracing::warn!(tag, "device_screenshot failed");
    ToolOutcome::ContentError {
        content: json!([{ "type": "text", "text": message }]),
        structured: json!({
            "error": {
                "_tag": tag,
                "operation": "screenshot",
                "failureCount": 1,
                "message": message,
            },
        }),
    }
}

async fn answer<T: ThreadAccessReads + ?Sized>(
    calls: &dyn DeviceCalls,
    threads: &T,
    scope: &McpInvocationScope,
    tool: Tool,
    input: &Input,
) -> Result<ToolOutcome, Stop> {
    check_here(&tool.access(), scope, threads).await?;
    let caller = require_thread_mcp_capability(scope, McpCapability::Device)
        .map_err(|_| refused(ACCESS_OFF))?;
    let devices = Devices {
        calls,
        thread_id: &caller.thread.thread_id,
    };
    match tool {
        Tool::List => devices.list(input).await.map(ToolOutcome::Success),
        Tool::Open => devices.open(input).await.map(ToolOutcome::Success),
        Tool::Screenshot => devices.screenshot(input).await,
        Tool::Close => devices.close(input).await.map(ToolOutcome::Success),
    }
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn items<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    let items = value.get(key).and_then(Value::as_array);
    items.map_or(&[], Vec::as_slice)
}

/// Every host: the encoded state keeps the kinds older clients do not know apart.
fn hosts_of(state: &Value) -> Vec<&Value> {
    ["hosts", "easHosts", "simlockHosts"]
        .into_iter()
        .flat_map(|key| items(state, key))
        .collect()
}

/// `text.slice(0, length)`.
fn cut(text: &str, length: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().take(length).collect();
    String::from_utf16_lossy(&units)
}

fn host_name(host: &Value) -> String {
    let id = text(host, "id").unwrap_or_default();
    match text(host, "label") {
        Some(label) => format!("'{label}' (hostId {id})"),
        None => format!("hostId {id}"),
    }
}

fn host_names(error: &Value) -> String {
    let names: Vec<String> = items(error, "hosts").iter().map(host_name).collect();
    names.join(", ")
}

/// The reason a host failed to start, when it did.
fn failure_of<'a>(state: &'a Value, host_id: &str) -> Option<&'a str> {
    let status = state.get("hostStatuses")?.get(host_id)?;
    (text(status, "status") == Some("failed"))
        .then(|| text(status, "detail"))?
        .filter(|detail| !detail.is_empty())
}

/// `resolveHostId`: a host by its id, or by a label that only one has.
fn resolve_host_id(state: &Value, host_id: Option<&str>) -> Result<Option<String>, Stop> {
    let Some(host_id) = host_id.filter(|id| !id.is_empty()) else {
        return Ok(None);
    };
    let hosts = hosts_of(state);
    if hosts.iter().any(|host| text(host, "id") == Some(host_id)) {
        return Ok(Some(host_id.to_owned()));
    }
    let wanted = host_id.to_lowercase();
    let same_label =
        |host: &&Value| text(host, "label").is_some_and(|label| label.to_lowercase() == wanted);
    let labelled: Vec<&Value> = hosts.iter().copied().filter(same_label).collect();
    if let [host] = labelled.as_slice() {
        return Ok(text(host, "id").map(str::to_owned));
    }
    let several = !labelled.is_empty();
    let candidates = if several { &labelled } else { &hosts };
    let mut listed: Vec<String> = candidates
        .iter()
        .take(10)
        .map(|host| {
            let label = cut(text(host, "label").unwrap_or_default(), 64);
            format!("{label} ({})", text(host, "id").unwrap_or_default())
        })
        .collect();
    if candidates.len() > 10 {
        listed.push(format!("{} more", candidates.len() - 10));
    }
    let selector = cut(host_id, 128);
    let listed = if listed.is_empty() {
        "none".to_owned()
    } else {
        listed.join(", ")
    };
    Err(refused(if several {
        format!("Several device hosts are named {selector}; pass one id: {listed}.")
    } else {
        format!("No device host {selector}. Known hosts: {listed}.")
    }))
}

/// The tools for one calling thread.
struct Devices<'a> {
    calls: &'a dyn DeviceCalls,
    thread_id: &'a str,
}

impl Devices<'_> {
    /// A method that fails with a `DeviceError`, also when the service does not answer.
    async fn work(
        &self,
        method: &str,
        payload: Value,
        host_id: Option<&str>,
    ) -> Result<Value, Stop> {
        let answered = self.calls.call(method, payload).await;
        answered.map_err(|failure| {
            let error = match failure {
                Failure::Fail(error) => DeviceError(error),
                Failure::Die(_) => {
                    tracing::warn!(method, "the device service did not answer a tool");
                    let host_id = host_id.unwrap_or(LOCAL_HOST_ID);
                    let label = (host_id == LOCAL_HOST_ID).then_some(LOCAL_HOST_LABEL);
                    DeviceError::host_unavailable(host_id, label, UNANSWERED, None)
                }
            };
            Stop::Device(error)
        })
    }

    async fn state(&self) -> Result<Value, Stop> {
        self.calls.call("state", json!({})).await.map_err(|_| {
            tracing::error!("the device state could not be read for a tool");
            Stop::Defect
        })
    }

    async fn locate(&self, method: &str, payload: Value) -> Result<Option<Value>, Stop> {
        let error = match self.calls.call(method, payload).await {
            Ok(found) => return Ok(Some(found).filter(|found| !found.is_null())),
            Err(Failure::Fail(error)) => error,
            Err(Failure::Die(_)) => Value::Null,
        };
        let device_id = text(&error, "deviceId").unwrap_or_default();
        let hosts = host_names(&error);
        match (text(&error, "_tag"), error.get("host")) {
            (Some("DeviceHostAmbiguousError"), _) => Err(refused(format!(
                "Device {device_id} is on more than one host: {hosts}. Pass hostId."
            ))),
            (Some("DeviceOnOtherHostError"), Some(host)) => Err(refused(format!(
                "Device {device_id} is not on {}. It is on {hosts}; pass that hostId.",
                host_name(host)
            ))),
            _ => {
                tracing::error!(method, "a device could not be looked up for a tool");
                Err(Stop::Defect)
            }
        }
    }

    /// The devices of every host, once device support is on.
    async fn listed(&self) -> Result<Value, Stop> {
        let state = self.work("list", json!({}), None).await?;
        if text(&state, "hostStatus") == Some("disabled") {
            return Err(refused(SUPPORT_OFF));
        }
        Ok(state)
    }

    async fn list(&self, input: &Input) -> Result<Value, Stop> {
        let state = self.listed().await?;
        let host_id = resolve_host_id(&state, input.host_id.as_deref())?;
        let on_host = |id: Option<&str>| host_id.is_none() || id == host_id.as_deref();
        let statuses = state.get("hostStatuses").and_then(Value::as_object);
        let statuses: Map<String, Value> = statuses
            .into_iter()
            .flatten()
            .filter(|(id, _)| on_host(Some(id.as_str())))
            .map(|(id, status)| (id.clone(), status.clone()))
            .collect();
        let mut hosts = hosts_of(&state);
        hosts.retain(|host| on_host(text(host, "id")));
        let devices = items(&state, "devices").iter();
        let devices: Vec<&Value> = devices
            .filter(|device| on_host(text(device, "hostId")))
            .collect();
        let open: Vec<Value> = self
            .sessions(&state)
            .map(|session| {
                json!({
                    "hostId": text(session, "hostId"),
                    "deviceId": text(session, "deviceId"),
                })
            })
            .collect();
        Ok(json!({ "hostStatuses": statuses, "hosts": hosts, "devices": devices, "open": open }))
    }

    /// The devices this thread has open, the last opened last.
    fn sessions<'s>(&'s self, state: &'s Value) -> impl DoubleEndedIterator<Item = &'s Value> {
        let sessions = items(state, "sessions").iter();
        sessions.filter(move |session| text(session, "threadId") == Some(self.thread_id))
    }

    async fn pick_device(
        &self,
        state: &Value,
        input: &Input,
        host_id: Option<&str>,
    ) -> Result<Value, Stop> {
        if let Some(device_id) = &input.device_id {
            return self.device_with_id(state, device_id, host_id).await;
        }
        let host_id = host_id.unwrap_or(LOCAL_HOST_ID);
        let platform = input.platform.as_deref();
        let candidates: Vec<&Value> = items(state, "devices")
            .iter()
            .filter(|device| {
                text(device, "hostId") == Some(host_id)
                    && (platform.is_none() || text(device, "platform") == platform)
            })
            .collect();
        let Some(first) = candidates.first() else {
            return Err(refused(match (failure_of(state, host_id), platform) {
                (Some(detail), _) => detail.to_owned(),
                (None, None) => {
                    "No simulators or emulators were found. Call device_list to see why.".to_owned()
                }
                (None, Some(platform)) => format!(
                    "No {platform} devices were found on host {host_id}. Call device_list to see why."
                ),
            }));
        };
        let mixed = candidates
            .iter()
            .any(|device| text(device, "platform") != text(first, "platform"));
        if mixed {
            return Err(refused(
                "Both iOS and Android devices are available; pass platform or deviceId.",
            ));
        }
        let is_booted = |device: &&&Value| device.get("booted") == Some(&Value::Bool(true));
        // Another thread's open session holds the device; this thread's own does not.
        let in_use = |device: &&&Value| {
            items(state, "sessions").iter().any(|session| {
                text(session, "threadId") != Some(self.thread_id)
                    && text(session, "hostId") == text(device, "hostId")
                    && text(session, "deviceId") == text(device, "id")
            })
        };
        let chosen = candidates
            .iter()
            .find(|device| is_booted(device) && !in_use(device))
            .or_else(|| candidates.iter().find(|device| !in_use(device)));
        let Some(chosen) = chosen else {
            return Err(refused(
                "Every device is already in use by another thread. Call device_list to see which are open.",
            ));
        };
        Ok((*chosen).clone())
    }

    async fn device_with_id(
        &self,
        state: &Value,
        device_id: &str,
        host_id: Option<&str>,
    ) -> Result<Value, Stop> {
        let mut wanted = json!({ "deviceId": device_id });
        if let Some(host_id) = host_id {
            wanted["hostId"] = json!(host_id);
        }
        if let Some(device) = self.locate("locateDevice", wanted).await? {
            return Ok(device);
        }
        let unlisted = json!({ "id": host_id });
        let mut hosts = hosts_of(state);
        let mut place = "any host".to_owned();
        if host_id.is_some() {
            hosts.retain(|host| text(host, "id") == host_id);
            let host = hosts.first().copied().unwrap_or(&unlisted);
            place = host_name(host);
            hosts = vec![host];
        }
        let mut reason = vec![format!("No device {device_id} on {place}.")];
        reason.extend(hosts.iter().filter_map(|host| {
            let detail = failure_of(state, text(host, "id")?)?;
            Some(format!("{} failed to start: {detail}", host_name(host)))
        }));
        reason.push("Call device_list for current ids.".to_owned());
        Err(refused(reason.join(" ")))
    }

    async fn open(&self, input: &Input) -> Result<Value, Stop> {
        let state = self.listed().await?;
        let host_id = resolve_host_id(&state, input.host_id.as_deref())?;
        let target = self.pick_device(&state, input, host_id.as_deref()).await?;
        let on_host = text(&target, "hostId").unwrap_or_default();
        // Consent and agent connectivity come before booting or registering a session.
        let readiness = json!({ "hostId": on_host });
        let readiness = self.work("agentReadinessIfSupported", readiness, Some(on_host));
        if readiness.await?.is_null() {
            return Err(refused(NOT_READY));
        }
        let mut opening = json!({ "input": {
            "threadId": self.thread_id,
            "hostId": on_host,
            "deviceId": text(&target, "id"),
            "platform": text(&target, "platform"),
        } });
        if let Some(root) = self.calls.workspace_root(self.thread_id).await {
            opening["context"] = json!({ "workspaceRoot": root });
        }
        let session = self.work("open", opening, Some(on_host)).await?;
        let host_id = text(&session, "hostId").unwrap_or_default();
        let device_id = text(&session, "deviceId").unwrap_or_default();
        let after = self.state().await?;
        let device = items(&after, "devices").iter().find(|device| {
            text(device, "hostId") == Some(host_id) && text(device, "id") == Some(device_id)
        });
        let device = device.unwrap_or(&target);

        // An Expo device and its agent-device daemon exist only once its session runs, and Android
        // ids change on boot, so the opened device is what the command is bound to.
        let mut opened =
            json!({ "threadId": self.thread_id, "hostId": host_id, "deviceId": device_id });
        let agent = self.work("agentTarget", opened.clone(), Some(host_id));
        let agent = agent.await?;
        let mut target_args = match text(&agent, "agentDeviceId") {
            Some(id) => agent_device_target_args(device, id),
            None => Vec::new(),
        };
        target_args.extend(items(&agent, "args").iter().filter_map(Value::as_str));
        opened["targetArgs"] = json!(target_args);
        let launcher = self.work("agentLauncher", opened, Some(host_id)).await?;
        let Some(command) = launcher.as_str() else {
            return Err(refused(CLOSED_MEANWHILE));
        };
        let hosts = hosts_of(&after);
        let host = hosts
            .iter()
            .find(|host| text(host, "id") == text(device, "hostId"));
        let kind = host.and_then(|host| text(host, "kind"));
        let quick_start =
            agent_device_quick_start(device, command, kind, text(&agent, "installDirectory"));
        Ok(json!({
            "device": device,
            "agentDevice": {
                "command": command,
                "targetArgs": target_args,
                "session": text(&agent, "session"),
            },
            "quickStart": quick_start,
        }))
    }

    /// The id of the host a call names, without starting any host.
    async fn named_host(&self, input: &Input) -> Result<Option<String>, Stop> {
        match input.host_id.as_deref() {
            None => Ok(None),
            named => resolve_host_id(&self.state().await?, named),
        }
    }

    async fn session_of(
        &self,
        device_id: &str,
        host_id: Option<&str>,
    ) -> Result<Option<Value>, Stop> {
        let mut wanted = json!({ "threadId": self.thread_id, "deviceId": device_id });
        if let Some(host_id) = host_id {
            wanted["hostId"] = json!(host_id);
        }
        self.locate("locateSession", wanted).await
    }

    async fn screenshot(&self, input: &Input) -> Result<ToolOutcome, Stop> {
        let host_id = self.named_host(input).await?;
        let host_id = host_id.as_deref();
        let target = match &input.device_id {
            Some(device_id) => self.session_of(device_id, host_id).await?,
            None => {
                let state = self.state().await?;
                let mut sessions = self.sessions(&state).rev();
                let last = sessions
                    .find(|session| host_id.is_none() || text(session, "hostId") == host_id);
                last.cloned()
            }
        };
        let target = target.ok_or_else(|| {
            refused(match &input.device_id {
                None => "No device is open in this thread. Call device_open first.".to_owned(),
                Some(id) => {
                    format!("Device {id} is not open in this thread. Call device_open first.")
                }
            })
        })?;
        let host_id = text(&target, "hostId");
        let wanted = json!({ "hostId": host_id, "deviceId": text(&target, "deviceId") });
        let shot = self.work("screenshot", wanted, host_id).await?;
        image_result(&shot).ok_or(Stop::Defect)
    }

    async fn close(&self, input: &Input) -> Result<Value, Stop> {
        let named = self.named_host(input).await?;
        let mut closing = json!({ "threadId": self.thread_id });
        let mut host_id = named.clone();
        if let Some(device_id) = &input.device_id {
            let open = self.session_of(device_id, named.as_deref()).await?;
            if let Some(open) = open {
                host_id = text(&open, "hostId").map(str::to_owned);
            }
            closing["deviceId"] = json!(device_id);
        }
        if let Some(host_id) = &host_id {
            closing["hostId"] = json!(host_id);
        }
        if let Some(shutdown) = input.shutdown {
            closing["shutdown"] = json!(shutdown);
        }
        self.work("close", closing, host_id.as_deref()).await?;
        Ok(json!({}))
    }
}

/// The result of a tool that answers an image, as `registerImageTool` of McpHttpServer.ts writes it.
fn image_result(shot: &Value) -> Option<ToolOutcome> {
    let png = text(shot, "png")?;
    let (width, height) = png_dimensions(png);
    let structured = json!({
        "device": shot.get("device")?,
        "screenshot": { "mimeType": "image/png", "width": width, "height": height },
    });
    let content = json!([
        { "type": "text", "text": stringify(&structured).ok()? },
        { "type": "image", "data": standard_base64(png), "mimeType": "image/png" },
    ]);
    Some(ToolOutcome::Content {
        content,
        structured,
    })
}

/// The alphabet and padding of base64, for text in base64url.
fn standard_base64(encoded: &str) -> String {
    let padding = "=".repeat(encoded.len().next_multiple_of(4) - encoded.len());
    encoded.replace('-', "+").replace('_', "/") + &padding
}

/// `pngDimensions` of base64url: zeros for what is no PNG.
fn png_dimensions(png: &str) -> (u32, u32) {
    // 32 characters are the 24 bytes up to the end of the size.
    let header = png.get(..32).and_then(base64_url_decode);
    let words: Vec<u32> = header
        .unwrap_or_default()
        .chunks(4)
        .map(|word| {
            let bytes = word.iter();
            bytes.fold(0, |value, byte| (value << 8) | u32::from(*byte))
        })
        .collect();
    match *words.as_slice() {
        [0x8950_4e47, 0x0d0a_1a0a, _, 0x4948_4452, width, height] => (width, height),
        _ => (0, 0),
    }
}

fn agent_device_target_args<'a>(device: &'a Value, id: &'a str) -> Vec<&'a str> {
    if text(device, "platform") == Some("ios") {
        vec!["--platform", "ios", "--udid", id]
    } else {
        vec!["--platform", "android", "--serial", id]
    }
}

fn shell_word(value: &str) -> String {
    let plain = |c: char| c.is_ascii_alphanumeric() || "_./:-".contains(c);
    if !value.is_empty() && value.chars().all(plain) {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', "'\"'\"'"))
    }
}

fn platform_notes(is_ios: bool, kind: Option<&str>, install_directory: Option<&str>) -> String {
    match kind {
        Some("simlock") => {
            let lease = "This device is leased from a Simlock pool (alpha in Ortres). The lease returns it to the pool, wiped, when it ends, so call device_close with shutdown: true when you are done. It starts with no apps installed.";
            match install_directory.filter(|directory| !directory.is_empty()) {
                Some(directory) => format!(
                    "{lease} agent-device accepts install for this lease only when run from {directory}."
                ),
                None => lease.to_owned(),
            }
        }
        Some("eas") => "This is an Expo Simulators session in the cloud. It bills the Expo account per minute until it stops, so call device_close with shutdown: true when you are done. It starts with no apps installed: install-from-source <url> installs a build from a URL (iOS needs a .tar.gz containing a .app), and install uploads one from this machine.".to_owned(),
        _ if is_ios => "First use builds an XCTest runner and can take a couple of minutes; later commands are fast.".to_owned(),
        _ => "The Android snapshot helper installs itself on first use.".to_owned(),
    }
}

/// `agentDeviceQuickStart` for the launcher `device_open` answers, which is bound to its device.
fn agent_device_quick_start(
    device: &Value,
    command: &str,
    host_kind: Option<&str>,
    install_directory: Option<&str>,
) -> String {
    let run = shell_word(command);
    let is_ios = text(device, "platform") == Some("ios");
    let name = text(device, "name").unwrap_or_default();
    let version = text(device, "version").unwrap_or_default();
    let density = if is_ios {
        "iOS saves 1x points; add --pixel-density <n> (3 on most iPhones) for device resolution, "
    } else {
        ""
    };
    [
        format!("The user is watching {name} ({version}) in the Device panel."),
        format!("Drive it with {run}. It is bound to this device and session, so it needs no --platform, --udid, --serial, --config or --session flags. Use this exact path; login shells may reset PATH."),
        "Every app launch, deep link, tap, text entry, alert, setting, screenshot and recording on this device goes through it. Run open <bundle-or-package-id> (apps lists them) before snapshots, CLI screenshots or input; it starts the session they need. Use device_screenshot just to look.".to_owned(),
        format!("  {run} open <bundle-or-package-id> --relaunch  # restarts the app; Expo dev clients connect to their Metro, --metro-port <port> picks it"),
        format!("  {run} open <bundle-or-package-id> <deep-link-url>"),
        format!("  {run} snapshot -i  # accessibility tree with @eN refs"),
        format!("  {run} press @e3 --settle"),
        format!("  {run} fill @e5 \"text\" --settle"),
        format!("  {run} alert accept"),
        format!("  {run} settings appearance dark  # also text-size, permission grant <name>"),
        format!("  {run} screenshot /tmp/shot.png  # {density}or call device_screenshot to look"),
        format!("  {run} record start --scope device /tmp/run.mp4  # then record stop"),
        format!("  {run} install <app> <path-to-.app-or-.apk>"),
        format!("Prefer snapshot refs over coordinates. Run {run} help <command> for flags and {run} help workflow for guides."),
        "Do not use simctl, idb, adb or ssh for those actions. They stay fine for builds, installs, code sync, Metro, port forwards, logs, test runners and what this command cannot do; come back to it for every UI action and screenshot so the user can watch.".to_owned(),
        "Each device_open returns its own command; opening another device does not retarget this one.".to_owned(),
        "The command is removed when the device closes or Ortres restarts. If it is missing, call device_open again.".to_owned(),
        platform_notes(is_ios, host_kind, install_directory),
    ]
    .join("\n")
}

#[cfg(test)]
#[path = "handlers_tests.rs"]
mod tests;
