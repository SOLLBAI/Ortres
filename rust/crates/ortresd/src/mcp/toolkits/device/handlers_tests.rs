//! The cases of `apps/server/src/mcp/toolkits/device/handlers.test.ts` that this file decides, over
//! a device service that answers from a table.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

use std::collections::HashMap;
use std::sync::Mutex;

use pretty_assertions::assert_eq;

use super::*;
use crate::auth_utils::base64_url_encode;
use crate::mcp::thread_access::tests::{Threads, live_thread_shell};
use crate::mcp::toolkits::tasks::handlers::tests::scope;

const THREAD: &str = "thread:tasks";

#[derive(Default)]
struct Fake {
    answers: HashMap<&'static str, Result<Value, Failure>>,
    calls: Mutex<Vec<(String, Value)>>,
    root: Option<String>,
}

impl DeviceCalls for Fake {
    fn call(&self, method: &str, payload: Value) -> BoxFuture<'_, Result<Value, Failure>> {
        let answer = self.answers.get(method).cloned();
        let answer = answer.unwrap_or_else(|| panic!("{method} was called"));
        let call = (method.to_owned(), payload);
        self.calls.lock().unwrap().push(call);
        async move { answer }.boxed()
    }

    fn workspace_root(&self, thread_id: &str) -> BoxFuture<'_, Option<String>> {
        assert_eq!(thread_id, THREAD);
        async { self.root.clone() }.boxed()
    }
}

fn device(host_id: &str, id: &str, platform: &str, booted: bool) -> Value {
    json!({
        "hostId": host_id,
        "id": id,
        "platform": platform,
        "name": "Phone",
        "version": "18.0",
        "booted": booted,
        "physical": false,
    })
}

fn state() -> Value {
    json!({
        "hostStatus": "ready",
        "hostStatuses": {
            "local": { "status": "ready" },
            "mini": { "status": "failed", "detail": "No Xcode." },
        },
        "hosts": [
            { "id": "local", "label": "This machine", "kind": "local" },
            { "id": "mini", "label": "Mac Mini", "kind": "ssh" },
        ],
        "easHosts": [{ "id": "cloud", "label": "Expo", "kind": "eas" }],
        "simlockHosts": [{ "id": "pool", "label": "Pool", "kind": "simlock" }],
        "devices": [
            device("local", "off", "ios", false),
            device("local", "on", "ios", true),
            device("cloud", "far", "android", true),
        ],
        "sessions": [
            { "threadId": THREAD, "hostId": "local", "deviceId": "on" },
            { "threadId": "other", "hostId": "local", "deviceId": "off" },
            { "threadId": THREAD, "hostId": "cloud", "deviceId": "far" },
        ],
    })
}

fn fake(answers: impl IntoIterator<Item = (&'static str, Value)>) -> Fake {
    let answers = answers.into_iter();
    let mut answers: HashMap<_, _> = answers.map(|(method, value)| (method, Ok(value))).collect();
    answers.entry("state").or_insert_with(|| Ok(state()));
    answers.entry("list").or_insert_with(|| Ok(state()));
    Fake {
        answers,
        ..Fake::default()
    }
}

impl Fake {
    fn failing(mut self, method: &'static str, failure: Failure) -> Self {
        self.answers.insert(method, Err(failure));
        self
    }

    fn sent(&self, method: &str) -> Value {
        let calls = self.calls.lock().unwrap();
        let sent = calls.iter().find(|(called, _)| called == method);
        sent.map(|(_, payload)| payload.clone()).unwrap()
    }

    async fn call_tool(&self, tool: Tool, arguments: Value) -> ToolOutcome {
        let mut caller = scope();
        caller.capabilities.insert(McpCapability::Device);
        self.call_as(&caller, tool, arguments).await
    }

    async fn call_as(
        &self,
        caller: &McpInvocationScope,
        tool: Tool,
        arguments: Value,
    ) -> ToolOutcome {
        let threads = Threads::of([live_thread_shell(THREAD)]);
        let input = decode(tool, arguments.as_object().unwrap()).unwrap();
        run(self, &threads, caller, tool, &input).await
    }
}

fn success(outcome: ToolOutcome) -> Value {
    match outcome {
        ToolOutcome::Success(value) => value,
        ToolOutcome::ErrorText(message) => panic!("refused: {message}"),
        _ => panic!("no result"),
    }
}

fn message(outcome: ToolOutcome) -> String {
    match outcome {
        ToolOutcome::ErrorText(message) => message,
        _ => panic!("no refusal"),
    }
}

/// The answers of a service that opens the booted local device.
fn opening() -> Fake {
    fake([
        ("agentReadinessIfSupported", json!({ "hostId": "local" })),
        (
            "open",
            json!({ "threadId": THREAD, "hostId": "local", "deviceId": "on" }),
        ),
        (
            "agentTarget",
            json!({ "agentDeviceId": "on", "session": "s-1", "args": ["--config", "c.json"] }),
        ),
        ("agentLauncher", json!("/opt/agent device")),
    ])
}

#[test]
fn what_node_must_read_is_not_decoded() {
    for (tool, arguments) in [
        (Tool::List, json!({ "deviceId": "on" })),
        (Tool::List, json!({ "hostId": null })),
        (Tool::Open, json!({ "hostId": " local" })),
        (Tool::Open, json!({ "hostId": "h".repeat(129) })),
        (Tool::Open, json!({ "platform": "web" })),
        (Tool::Close, json!({ "shutdown": "yes" })),
        (Tool::Screenshot, json!({ "deviceId": "" })),
    ] {
        assert!(decode(tool, arguments.as_object().unwrap()).is_none());
    }
}

#[tokio::test]
async fn lists_every_host_or_the_named_one() {
    let devices = fake([]);
    let all = success(devices.call_tool(Tool::List, json!({ "hostId": "" })).await);
    let hosts: Vec<&str> = items(&all, "hosts")
        .iter()
        .map(|host| text(host, "id").unwrap())
        .collect();
    assert_eq!(hosts, ["local", "mini", "cloud", "pool"]);
    assert_eq!(
        all["open"],
        json!([
            { "hostId": "local", "deviceId": "on" },
            { "hostId": "cloud", "deviceId": "far" },
        ])
    );
    let named = json!({ "hostId": "EXPO" });
    let one = success(devices.call_tool(Tool::List, named).await);
    assert_eq!(items(&one, "hosts").len(), 1);
    assert_eq!(items(&one, "devices").len(), 1);
    assert_eq!(one["hostStatuses"], json!({}));
    let unknown = json!({ "hostId": "nope" });
    assert_eq!(
        message(devices.call_tool(Tool::List, unknown).await),
        "No device host nope. Known hosts: This machine (local), Mac Mini (mini), Expo (cloud), Pool (pool)."
    );
}

#[tokio::test]
async fn refuses_without_access_or_while_support_is_off() {
    let refused = fake([]).call_as(&scope(), Tool::List, json!({})).await;
    assert_eq!(message(refused), ACCESS_OFF);
    let off = fake([("list", json!({ "hostStatus": "disabled" }))]);
    for tool in [Tool::List, Tool::Open] {
        assert_eq!(message(off.call_tool(tool, json!({})).await), SUPPORT_OFF);
    }
    let silent = fake([]).failing("list", Failure::Die(json!("gone")));
    assert_eq!(
        message(silent.call_tool(Tool::List, json!({})).await),
        format!("This machine is unavailable: {UNANSWERED}")
    );
}

#[tokio::test]
async fn opens_the_booted_device_and_binds_the_command_to_it() {
    let mut devices = opening();
    devices.root = Some("/work".to_owned());
    let opened = success(devices.call_tool(Tool::Open, json!({})).await);
    assert_eq!(
        devices.sent("open"),
        json!({
            "input": {
                "threadId": THREAD,
                "hostId": "local",
                "deviceId": "on",
                "platform": "ios",
            },
            "context": { "workspaceRoot": "/work" },
        })
    );
    let args = json!(["--platform", "ios", "--udid", "on", "--config", "c.json"]);
    assert_eq!(devices.sent("agentLauncher")["targetArgs"], args);
    assert_eq!(
        opened["agentDevice"],
        json!({ "command": "/opt/agent device", "targetArgs": args, "session": "s-1" })
    );
    assert_eq!(opened["device"]["id"], "on");
    let quick_start = opened["quickStart"].as_str().unwrap();
    assert!(quick_start.starts_with(
        "The user is watching Phone (18.0) in the Device panel.\nDrive it with '/opt/agent device'. It is bound"
    ));
    assert!(quick_start.contains("\n  '/opt/agent device' press @e3 --settle\n"));
    assert!(quick_start.ends_with("later commands are fast."));
}

#[tokio::test]
async fn open_picks_a_booted_device_no_other_thread_uses_and_honours_an_explicit_one() {
    let mut devices = opening();
    let mut table = state();
    table["devices"] = json!([
        device("local", "busy", "ios", true),
        device("local", "free", "ios", true),
    ]);
    table["sessions"] = json!([
        { "threadId": "other", "hostId": "local", "deviceId": "busy" },
    ]);
    let listed = table.clone();
    devices.answers.insert("state", Ok(table));
    devices.answers.insert("list", Ok(listed));
    devices.answers.insert(
        "open",
        Ok(json!({ "threadId": THREAD, "hostId": "local", "deviceId": "free" })),
    );
    devices.answers.insert(
        "agentTarget",
        Ok(json!({ "agentDeviceId": "free", "session": "s-1", "args": [] })),
    );
    success(devices.call_tool(Tool::Open, json!({})).await);
    assert_eq!(devices.sent("open")["input"]["deviceId"], "free");

    let mut explicit = opening();
    let mut table = state();
    table["devices"] = json!([
        device("local", "busy", "ios", true),
        device("local", "free", "ios", true),
    ]);
    table["sessions"] = json!([
        { "threadId": "other", "hostId": "local", "deviceId": "busy" },
    ]);
    let listed = table.clone();
    explicit.answers.insert("state", Ok(table));
    explicit.answers.insert("list", Ok(listed));
    explicit
        .answers
        .insert("locateDevice", Ok(device("local", "busy", "ios", true)));
    explicit.answers.insert(
        "open",
        Ok(json!({ "threadId": THREAD, "hostId": "local", "deviceId": "busy" })),
    );
    explicit.answers.insert(
        "agentTarget",
        Ok(json!({ "agentDeviceId": "busy", "session": "s-1", "args": [] })),
    );
    success(
        explicit
            .call_tool(Tool::Open, json!({ "deviceId": "busy" }))
            .await,
    );
    assert_eq!(explicit.sent("open")["input"]["deviceId"], "busy");
}

#[tokio::test]
async fn open_names_why_there_is_no_device() {
    let open = async |devices: &Fake, arguments: Value| {
        message(devices.call_tool(Tool::Open, arguments).await)
    };
    let mut devices = opening();
    assert_eq!(
        open(&devices, json!({ "platform": "android" })).await,
        "No android devices were found on host local. Call device_list to see why."
    );
    assert_eq!(
        open(&devices, json!({ "hostId": "mini" })).await,
        "No Xcode."
    );

    devices.answers.insert("locateDevice", Ok(Value::Null));
    assert_eq!(
        open(&devices, json!({ "deviceId": "x" })).await,
        "No device x on any host. 'Mac Mini' (hostId mini) failed to start: No Xcode. Call device_list for current ids."
    );
    assert_eq!(
        open(&devices, json!({ "deviceId": "x", "hostId": "local" })).await,
        "No device x on 'This machine' (hostId local). Call device_list for current ids."
    );
    let elsewhere = json!({
        "_tag": "DeviceOnOtherHostError",
        "deviceId": "x",
        "host": { "id": "local", "label": "This machine" },
        "hosts": [{ "id": "mini" }],
    });
    let devices = devices.failing("locateDevice", Failure::Fail(elsewhere));
    assert_eq!(
        open(&devices, json!({ "deviceId": "x" })).await,
        "Device x is not on 'This machine' (hostId local). It is on hostId mini; pass that hostId."
    );

    let mut devices = opening();
    devices.answers.insert("agentLauncher", Ok(Value::Null));
    assert_eq!(open(&devices, json!({})).await, CLOSED_MEANWHILE);
    let mut devices = opening();
    let unready = Ok(Value::Null);
    devices.answers.insert("agentReadinessIfSupported", unready);
    assert_eq!(open(&devices, json!({})).await, NOT_READY);
    let calls = devices.calls.lock().unwrap();
    assert!(!calls.iter().any(|(method, _)| method == "open"));
}

#[tokio::test]
async fn closes_the_device_where_it_is_open() {
    let session = json!({ "threadId": THREAD, "hostId": "cloud", "deviceId": "far" });
    let devices = fake([("locateSession", session), ("close", Value::Null)]);
    let close = json!({ "deviceId": "far", "shutdown": true });
    let closed = success(devices.call_tool(Tool::Close, close).await);
    assert_eq!(closed, json!({}));
    assert_eq!(
        devices.sent("close"),
        json!({ "threadId": THREAD, "deviceId": "far", "hostId": "cloud", "shutdown": true })
    );
    let devices = fake([("close", Value::Null)]);
    success(devices.call_tool(Tool::Close, json!({})).await);
    assert_eq!(devices.sent("close"), json!({ "threadId": THREAD }));
}

#[tokio::test]
async fn screenshots_the_last_opened_device_and_words_its_failures() {
    let mut png = vec![0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13];
    png.extend(b"IHDR");
    png.extend([0, 0, 1, 2, 0, 0, 0, 7, 0xff]);
    let shot =
        json!({ "device": device("cloud", "far", "android", true), "png": base64_url_encode(png) });
    let devices = fake([("screenshot", shot)]);
    let ToolOutcome::Content {
        content,
        structured,
    } = devices.call_tool(Tool::Screenshot, json!({})).await
    else {
        panic!("no image");
    };
    assert_eq!(
        devices.sent("screenshot"),
        json!({ "hostId": "cloud", "deviceId": "far" })
    );
    assert_eq!(
        structured["screenshot"],
        json!({ "mimeType": "image/png", "width": 258, "height": 7 })
    );
    assert_eq!(content[0]["text"], stringify(&structured).unwrap());
    assert_eq!(
        content[1],
        json!({
            "type": "image",
            "data": "iVBORw0KGgoAAAANSUhEUgAAAQIAAAAH/w==",
            "mimeType": "image/png",
        })
    );
    assert_eq!(png_dimensions("AAAA"), (0, 0));

    let failure = json!({ "_tag": "DeviceNotFoundError", "hostId": "cloud", "deviceId": "far" });
    let failing = devices.failing("screenshot", Failure::Fail(failure));
    let rejected = json!({ "_tag": "DeviceOperationError", "operation": "screenshot", "reason": "hub_rejected", "hostId": "cloud", "deviceId": "far" });
    let rejecting = fake([]).failing("screenshot", Failure::Fail(rejected));
    let mut closed = state();
    closed["sessions"] = json!([]);
    for (devices, tag, said) in [
        (
            failing,
            "DeviceNotFoundError",
            "Device far was not found on host cloud.",
        ),
        (
            rejecting,
            "DeviceOperationError",
            "device_open if it needs to be reopened.",
        ),
        (
            fake([("state", closed)]),
            "DeviceToolUnavailableError",
            "No device is open in this thread. Call device_open first.",
        ),
    ] {
        let outcome = devices.call_tool(Tool::Screenshot, json!({})).await;
        let ToolOutcome::ContentError {
            content,
            structured,
        } = outcome
        else {
            panic!("no failure: {tag}");
        };
        let error = &structured["error"];
        assert_eq!(error["_tag"], tag);
        assert_eq!(error["operation"], "screenshot");
        assert_eq!(error["failureCount"], 1);
        assert_eq!(error["message"], content[0]["text"]);
        assert!(
            error["message"].as_str().unwrap().ends_with(said),
            "{error}"
        );
    }
}

#[test]
fn notes_the_platform_and_the_host() {
    let phone = device("pool", "p", "android", true);
    let of = |kind, directory| agent_device_quick_start(&phone, "agent", kind, directory);
    assert!(of(None, None).ends_with("installs itself on first use."));
    assert!(of(None, None).contains("shot.png  # or call device_screenshot to look\n"));
    assert!(of(Some("eas"), None).contains("\nThis is an Expo Simulators session"));
    assert!(of(Some("simlock"), Some("/lease")).ends_with("only when run from /lease."));
    assert!(of(Some("simlock"), Some("")).ends_with("It starts with no apps installed."));
}
