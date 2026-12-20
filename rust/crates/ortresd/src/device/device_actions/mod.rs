#![allow(dead_code)]
//! Port of `apps/server/src/device/DeviceActions.ts` lines 1–315.

use std::collections::BTreeMap;

use serde_json::{Value, json};

pub mod serve_sim_permissions;

use serve_sim_permissions::{read_android, read_ios, run_android, serve_sim_permissions};

/// `decodeAxStatus = Schema.decodeUnknownEffect(Schema.fromJsonString(Schema.Record(Schema.String, Schema.String)))`
pub fn decode_ax_status(input: &str) -> Result<BTreeMap<String, String>, serde_json::Error> {
    serde_json::from_str::<BTreeMap<String, String>>(input)
}

/// `encodePushPayload = Schema.encodeUnknownEffect(Schema.fromJsonString(Schema.Record(Schema.String, Schema.Unknown)))`
pub fn encode_push_payload(payload: &Value) -> Result<String, serde_json::Error> {
    let _: BTreeMap<String, Value> = serde_json::from_value(payload.clone())?;
    serde_json::to_string(payload)
}

pub const IOS_ACTIONS: &[&str] = &[
    "setAppearance",
    "setTextSize",
    "setToggle",
    "setLiquidGlass",
    "setColorFilter",
    "setLocation",
    "clearLocation",
    "setPermission",
    "openUrl",
    "launchApp",
    "terminateApp",
    "sendPush",
];

pub const ANDROID_ACTIONS: &[&str] = &[
    "setAppearance",
    "setTextSize",
    "setToggle",
    "setOrientation",
    "setLocation",
    "clearLocation",
    "setPermission",
    "openUrl",
    "launchApp",
    "terminateApp",
];

pub const IOS_TOGGLES: &[&str] = &[
    "reduceMotion",
    "increaseContrast",
    "reduceTransparency",
    "showBorders",
    "voiceOver",
];

pub const ANDROID_TOGGLES: &[&str] = &["reduceMotion", "networkEnabled"];

pub fn supports_action(platform: &str, input: &Value) -> bool {
    let actions = if platform == "ios" {
        IOS_ACTIONS
    } else {
        ANDROID_ACTIONS
    };
    let action_type = input.get("type").and_then(Value::as_str).unwrap_or("");
    if !actions.contains(&action_type) {
        return false;
    }
    if action_type == "setToggle" {
        let setting = input.get("setting").and_then(Value::as_str).unwrap_or("");
        return (if platform == "ios" {
            IOS_TOGGLES
        } else {
            ANDROID_TOGGLES
        })
        .contains(&setting);
    }
    true
}

pub const IOS_TEXT_SIZES: &[(&str, &str)] = &[
    ("small", "small"),
    ("default", "large"),
    ("large", "extra-extra-large"),
    ("extra-large", "accessibility-large"),
];

pub const ANDROID_TEXT_SIZES: &[(&str, &str)] = &[
    ("small", "0.85"),
    ("default", "1.0"),
    ("large", "1.15"),
    ("extra-large", "1.3"),
];

pub fn text_size_from_ios(category: &str) -> &'static str {
    let entry = IOS_TEXT_SIZES.iter().find(|(_, value)| *value == category);
    if let Some((size, _)) = entry {
        return size;
    }
    if category.starts_with("accessibility") {
        return "extra-large";
    }
    if category == "extra-small" || category == "small" || category == "medium" {
        return "small";
    }
    if category.contains("extra") {
        "large"
    } else {
        "default"
    }
}

pub fn text_size_from_android(scale: f64) -> &'static str {
    if scale <= 0.9 {
        return "small";
    }
    if scale >= 1.25 {
        return "extra-large";
    }
    if scale >= 1.1 {
        return "large";
    }
    "default"
}

pub const IOS_TOGGLE_OPTIONS: &[(&str, &str)] = &[
    ("reduceMotion", "reduce-motion"),
    ("increaseContrast", "increase-contrast"),
    ("reduceTransparency", "reduce-transparency"),
    ("showBorders", "show-borders"),
    ("voiceOver", "voiceover"),
];

pub const IOS_TCC_SERVICES: &[(&str, &str)] = &[
    ("camera", "camera"),
    ("microphone", "microphone"),
    ("photos", "photos"),
    ("contacts", "contacts"),
    ("calendar", "calendar"),
    ("reminders", "reminders"),
    ("motion", "motion"),
    ("media-library", "media-library"),
    ("faceid", "faceid"),
];

pub const ANDROID_PERMISSIONS: &[(&str, &[&str])] = &[
    ("camera", &["android.permission.CAMERA"]),
    ("microphone", &["android.permission.RECORD_AUDIO"]),
    (
        "photos",
        &[
            "android.permission.READ_MEDIA_IMAGES",
            "android.permission.READ_EXTERNAL_STORAGE",
        ],
    ),
    (
        "contacts",
        &[
            "android.permission.READ_CONTACTS",
            "android.permission.WRITE_CONTACTS",
        ],
    ),
    (
        "calendar",
        &[
            "android.permission.READ_CALENDAR",
            "android.permission.WRITE_CALENDAR",
        ],
    ),
    (
        "location",
        &[
            "android.permission.ACCESS_FINE_LOCATION",
            "android.permission.ACCESS_COARSE_LOCATION",
        ],
    ),
    ("notifications", &["android.permission.POST_NOTIFICATIONS"]),
    ("motion", &["android.permission.ACTIVITY_RECOGNITION"]),
];

pub const ANDROID_GRAVITY: &[(&str, &str)] = &[
    ("portrait", "0:9.81:0"),
    ("landscape_left", "9.81:0:0"),
    ("portrait_upside_down", "0:-9.81:0"),
    ("landscape_right", "-9.81:0:0"),
];

pub const ANDROID_ROTATION: &[(&str, &str)] = &[
    ("portrait", "0"),
    ("landscape_left", "1"),
    ("portrait_upside_down", "2"),
    ("landscape_right", "3"),
];

pub const ANDROID_LANDSCAPE_NATIVE_ROTATION: &[(&str, &str)] = &[
    ("portrait", "landscape_right"),
    ("landscape_left", "portrait"),
    ("portrait_upside_down", "landscape_left"),
    ("landscape_right", "portrait_upside_down"),
];

pub fn is_landscape_native(wm_size: Option<&str>) -> bool {
    let Some(wm_size) = wm_size.filter(|value| !value.is_empty()) else {
        return false;
    };
    let size = {
        let bytes = wm_size.as_bytes();
        let mut matches: Vec<(f64, f64)> = Vec::new();
        let mut index = 0usize;
        while index < bytes.len() {
            if bytes[index..].starts_with(b"size: ") {
                let mut cursor = index + "size: ".len();
                let width_start = cursor;
                while cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
                    cursor += 1;
                }
                if cursor > width_start && bytes.get(cursor) == Some(&b'x') {
                    let width_text = &wm_size[width_start..cursor];
                    cursor += 1;
                    let height_start = cursor;
                    while cursor < bytes.len() && bytes[cursor].is_ascii_digit() {
                        cursor += 1;
                    }
                    if cursor > height_start {
                        let height_text = &wm_size[height_start..cursor];
                        if let (Ok(width), Ok(height)) =
                            (width_text.parse::<f64>(), height_text.parse::<f64>())
                        {
                            matches.push((width, height));
                            index = cursor;
                            continue;
                        }
                    }
                }
            }
            index += 1;
        }
        matches.last().copied()
    };
    size.is_some_and(|(width, height)| width > height)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandResult {
    pub stdout: String,
    pub stderr: String,
    pub code: i32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RunOptions {
    pub stdin: Option<String>,
}

/// `Runner = DeviceHostReady["run"]`.
pub type Runner = dyn Fn(&str, &[String], Option<&RunOptions>) -> CommandResult;

#[derive(Debug, Clone, Default)]
pub struct DeviceHostHelpers {
    pub serve_sim_ax_settings: Option<String>,
    pub serve_sim_cli: Option<String>,
}

pub struct DeviceHostReady {
    pub node_path: String,
    pub helpers: DeviceHostHelpers,
    pub run: Box<Runner>,
}

fn unavailable_error(operation: &str, platform: &str, reason: &str) -> Value {
    json!({
        "_tag": "DeviceActionUnavailableError",
        "operation": operation,
        "platform": platform,
        "reason": reason,
    })
}

fn ok(operation: &str, result: CommandResult) -> Result<String, Value> {
    if result.code == 0 {
        return Ok(result.stdout);
    }
    let code = result.code;
    let cause = json!({"stdout": result.stdout, "stderr": result.stderr, "code": code});
    Err(json!({
        "_tag": "DeviceOperationError",
        "operation": operation,
        "reason": "command_failed",
        "exitCode": code,
        "cause": cause,
    }))
}

fn str_field<'a>(input: &'a Value, key: &str) -> &'a str {
    input.get(key).and_then(Value::as_str).unwrap_or("")
}

fn bool_field(input: &Value, key: &str) -> bool {
    input.get(key).and_then(Value::as_bool).unwrap_or(false)
}

fn lookup_table<'a>(table: &'a [(&'a str, &'a str)], key: &str) -> Option<&'a str> {
    table
        .iter()
        .find(|(candidate, _)| *candidate == key)
        .map(|(_, value)| *value)
}

fn simctl(run: &Runner, udid: &str, args: &[String], operation: &str) -> Result<String, Value> {
    let mut command_args = vec!["simctl".to_owned()];
    if let Some(first) = args.first() {
        command_args.push(first.clone());
    }
    command_args.push(udid.to_owned());
    command_args.extend(args.iter().skip(1).cloned());
    let result = run("xcrun", &command_args, None);
    ok(operation, result)
}

fn ax_settings(ready: &DeviceHostReady, udid: &str, args: &[String]) -> Result<String, Value> {
    let Some(helper) = ready.helpers.serve_sim_ax_settings.as_deref() else {
        return Err(unavailable_error("accessibility", "ios", "helper_missing"));
    };
    let mut command_args = vec![
        "simctl".to_owned(),
        "spawn".to_owned(),
        udid.to_owned(),
        helper.to_owned(),
    ];
    command_args.extend(args.iter().cloned());
    let result = (ready.run)("xcrun", &command_args, None);
    ok("accessibility", result)
}

fn run_ios(ready: &DeviceHostReady, input: &Value) -> Result<(), Value> {
    let udid = str_field(input, "deviceId");
    let run = ready.run.as_ref();
    match str_field(input, "type") {
        "setAppearance" => {
            simctl(
                run,
                udid,
                &[
                    "ui".to_owned(),
                    "appearance".to_owned(),
                    str_field(input, "value").to_owned(),
                ],
                "appearance",
            )?;
        }
        "setTextSize" => {
            let value = str_field(input, "value");
            let mapped = lookup_table(IOS_TEXT_SIZES, value).unwrap_or(value);
            simctl(
                run,
                udid,
                &[
                    "ui".to_owned(),
                    "content_size".to_owned(),
                    mapped.to_owned(),
                ],
                "text size",
            )?;
        }
        "setToggle" => {
            let setting = str_field(input, "setting");
            let value = bool_field(input, "value");
            if setting == "increaseContrast" {
                simctl(
                    run,
                    udid,
                    &[
                        "ui".to_owned(),
                        "increase_contrast".to_owned(),
                        if value { "enabled" } else { "disabled" }.to_owned(),
                    ],
                    "increase contrast",
                )?;
            } else {
                let Some(option) = lookup_table(IOS_TOGGLE_OPTIONS, setting) else {
                    return Err(unavailable_error("setToggle", "ios", "unsupported"));
                };
                ax_settings(
                    ready,
                    udid,
                    &[
                        "set".to_owned(),
                        option.to_owned(),
                        if value { "on" } else { "off" }.to_owned(),
                    ],
                )?;
            }
        }
        "setLiquidGlass" => {
            ax_settings(
                ready,
                udid,
                &[
                    "set".to_owned(),
                    "liquid-glass".to_owned(),
                    str_field(input, "value").to_owned(),
                ],
            )?;
        }
        "setColorFilter" => {
            ax_settings(
                ready,
                udid,
                &[
                    "set".to_owned(),
                    "color-filter".to_owned(),
                    str_field(input, "value").to_owned(),
                ],
            )?;
        }
        "setLocation" => {
            let latitude = input.get("latitude").and_then(Value::as_f64).unwrap_or(0.0);
            let longitude = input
                .get("longitude")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            simctl(
                run,
                udid,
                &[
                    "location".to_owned(),
                    "set".to_owned(),
                    format!("{latitude},{longitude}"),
                ],
                "location",
            )?;
        }
        "clearLocation" => {
            simctl(
                run,
                udid,
                &["location".to_owned(), "clear".to_owned()],
                "location",
            )?;
        }
        "setPermission" => {
            let permission = str_field(input, "permission");
            let decision = str_field(input, "decision");
            let app_id = str_field(input, "appId");
            if permission == "notifications" {
                serve_sim_permissions(ready, udid, decision, permission, app_id)?;
                return Ok(());
            }
            let service = if permission == "location" {
                Some("location")
            } else {
                lookup_table(IOS_TCC_SERVICES, permission)
            };
            let Some(service) = service else {
                return Err(unavailable_error("permission", "ios", "unsupported"));
            };
            simctl(
                run,
                udid,
                &[
                    "privacy".to_owned(),
                    decision.to_owned(),
                    service.to_owned(),
                    app_id.to_owned(),
                ],
                "permission",
            )?;
        }
        "openUrl" => {
            simctl(
                run,
                udid,
                &["openurl".to_owned(), str_field(input, "url").to_owned()],
                "open url",
            )?;
        }
        "launchApp" => {
            simctl(
                run,
                udid,
                &["launch".to_owned(), str_field(input, "appId").to_owned()],
                "launch",
            )?;
        }
        "terminateApp" => {
            simctl(
                run,
                udid,
                &["terminate".to_owned(), str_field(input, "appId").to_owned()],
                "terminate",
            )?;
        }
        "sendPush" => {
            let app_id = str_field(input, "appId");
            let payload = match input.get("payload") {
                Some(Value::String(alert)) => json!({"aps": {"alert": alert}}),
                Some(other) => other.clone(),
                None => Value::Null,
            };
            let encoded = encode_push_payload(&payload).map_err(|_| {
                json!({
                    "_tag": "DeviceOperationError",
                    "operation": "push",
                    "reason": "invalid_payload",
                })
            })?;
            let command_args = vec![
                "simctl".to_owned(),
                "push".to_owned(),
                udid.to_owned(),
                app_id.to_owned(),
                "-".to_owned(),
            ];
            let options = RunOptions {
                stdin: Some(encoded),
            };
            let result = (ready.run)("xcrun", &command_args, Some(&options));
            ok("push", result)?;
        }
        "shake" | "setOrientation" => {
            return Err(unavailable_error(
                str_field(input, "type"),
                "ios",
                "unsupported",
            ));
        }
        _ => {}
    }
    Ok(())
}

pub fn run_device_action(
    ready: &DeviceHostReady,
    platform: &str,
    input: &Value,
) -> Result<(), Value> {
    if !supports_action(platform, input) {
        return Err(unavailable_error(
            str_field(input, "type"),
            platform,
            "unsupported",
        ));
    }
    if platform == "ios" {
        run_ios(ready, input)
    } else {
        run_android(ready.run.as_ref(), input)
    }
}

pub fn read_device_detail(ready: &DeviceHostReady, platform: &str, device_id: &str) -> Value {
    if platform == "ios" {
        read_ios(ready, device_id)
    } else {
        read_android(ready.run.as_ref(), device_id)
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod run_tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct Call {
        command: String,
        args: Vec<String>,
        stdin: Option<String>,
    }

    struct Response {
        stdout: String,
        stderr: String,
        code: i32,
    }

    impl Response {
        fn code(code: i32) -> Response {
            Response {
                stdout: String::new(),
                stderr: String::new(),
                code,
            }
        }

        fn stdout(stdout: &str) -> Response {
            Response {
                stdout: stdout.to_owned(),
                stderr: String::new(),
                code: 0,
            }
        }
    }

    fn default_helpers() -> DeviceHostHelpers {
        DeviceHostHelpers {
            serve_sim_ax_settings: Some("/hub/simax/serve-sim-ax-settings".to_owned()),
            serve_sim_cli: Some("/hub/serve-sim.js".to_owned()),
        }
    }

    fn make_ready(
        respond: impl Fn(&Call) -> Response + 'static,
        helpers: DeviceHostHelpers,
    ) -> (DeviceHostReady, Rc<RefCell<Vec<Call>>>) {
        let calls = Rc::new(RefCell::new(Vec::new()));
        let recorded = Rc::clone(&calls);
        let ready = DeviceHostReady {
            node_path: "/node".to_owned(),
            helpers,
            run: Box::new(move |command, args, options| {
                let call = Call {
                    command: command.to_owned(),
                    args: args.to_vec(),
                    stdin: options.and_then(|value| value.stdin.clone()),
                };
                recorded.borrow_mut().push(call.clone());
                let response = respond(&call);
                CommandResult {
                    stdout: response.stdout,
                    stderr: response.stderr,
                    code: response.code,
                }
            }),
        };
        (ready, calls)
    }

    fn parse_shell_arg(arg: &str) -> String {
        let mut out = String::new();
        let mut chars = arg.chars();
        while let Some(character) = chars.next() {
            if character == '\'' {
                for inner in chars.by_ref() {
                    if inner == '\'' {
                        break;
                    }
                    out.push(inner);
                }
            } else if character == '\\' {
                if let Some(next) = chars.next() {
                    out.push(next);
                }
            } else {
                out.push(character);
            }
        }
        out
    }

    #[test]
    fn opens_the_complete_android_urls() {
        let urls = [
            "https://example.com/callback?code=1&state=2",
            "https://example.com/it's?a=1&b=2",
            "https://example.com/a b?key=value",
            "https://example.com/plain",
        ];
        for url in urls {
            let (ready, calls) = make_ready(|_| Response::code(0), default_helpers());
            run_device_action(
                &ready,
                "android",
                &json!({"type": "openUrl", "deviceId": "emulator-5554", "url": url}),
            )
            .unwrap();
            let calls = calls.borrow();
            let args = &calls[0].args;
            let prefix: Vec<&str> = args.iter().take(4).map(String::as_str).collect();
            assert_eq!(prefix, vec!["-s", "emulator-5554", "shell", "am"]);
            let words: Vec<String> = args
                .iter()
                .skip(4)
                .map(|arg| parse_shell_arg(arg))
                .collect();
            assert_eq!(
                words,
                vec![
                    "start".to_owned(),
                    "-a".to_owned(),
                    "android.intent.action.VIEW".to_owned(),
                    "-d".to_owned(),
                    url.to_owned(),
                ]
            );
        }
    }

    #[test]
    fn rotates_from_the_natural_orientation_reported_by_wm_size() {
        let cases: &[(&str, &str, &str, &str)] = &[
            (
                "emulator-5554",
                "Physical size: 2560x1600",
                "portrait",
                "-9.81:0:0",
            ),
            (
                "emulator-5554",
                "Physical size: 2560x1600",
                "landscape_left",
                "0:9.81:0",
            ),
            ("R5CT1234", "Physical size: 2560x1600", "portrait", "3"),
            (
                "R5CT1234",
                "Physical size: 2560x1600",
                "landscape_left",
                "0",
            ),
            (
                "R5CT1234",
                "Physical size: 1080x1920\nOverride size: 1920x1080",
                "portrait",
                "3",
            ),
        ];
        for (device_id, wm_size, value, expected) in cases {
            let wm_size = (*wm_size).to_owned();
            let (ready, calls) = make_ready(
                move |call| {
                    if call.args.join(" ").ends_with("shell wm size") {
                        Response::stdout(&format!("{wm_size}\n"))
                    } else {
                        Response::code(0)
                    }
                },
                default_helpers(),
            );
            run_device_action(
                &ready,
                "android",
                &json!({"type": "setOrientation", "deviceId": device_id, "value": value}),
            )
            .unwrap();
            let calls = calls.borrow();
            let last = calls
                .last()
                .and_then(|call| call.args.last())
                .cloned()
                .unwrap_or_default();
            assert_eq!(last, *expected);
        }
    }

    #[test]
    fn reports_android_permission_changes_that_no_pm_command_applied() {
        let cases: &[(&str, &str, &str)] = &[
            ("camera", "grant", "android.permission.CAMERA"),
            ("photos", "revoke", "android.permission.READ_MEDIA_IMAGES"),
        ];
        for (permission, decision, first_permission) in cases {
            let (ready, _calls) = make_ready(
                |call| Response {
                    stdout: String::new(),
                    stderr: format!(
                        "Unknown package: {}",
                        call.args.last().map(String::as_str).unwrap_or("")
                    ),
                    code: 1,
                },
                default_helpers(),
            );
            let error = run_device_action(
                &ready,
                "android",
                &json!({
                    "type": "setPermission",
                    "deviceId": "emulator-5554",
                    "appId": "com.example.missing",
                    "permission": permission,
                    "decision": decision,
                }),
            )
            .unwrap_err();
            assert_eq!(error["_tag"], "DeviceOperationError");
            assert_eq!(error["operation"], "permission");
            assert_eq!(
                error["cause"]["stderr"],
                format!("Unknown package: {first_permission}")
            );
        }
    }

    #[test]
    fn keeps_a_partially_applied_android_permission_change() {
        let cases: &[(&str, &[&str], usize)] = &[
            (
                "photos",
                &[
                    "android.permission.READ_MEDIA_IMAGES",
                    "android.permission.READ_EXTERNAL_STORAGE",
                ],
                1,
            ),
            (
                "contacts",
                &[
                    "android.permission.READ_CONTACTS",
                    "android.permission.WRITE_CONTACTS",
                ],
                0,
            ),
        ];
        for (permission, permissions, success) in cases {
            let permissions = permissions.to_vec();
            let responder_permissions = permissions.clone();
            let success = *success;
            let (ready, calls) = make_ready(
                move |call| {
                    let last = call.args.last().map(String::as_str).unwrap_or("");
                    Response::code(if last == responder_permissions[success] {
                        0
                    } else {
                        1
                    })
                },
                default_helpers(),
            );
            let result = run_device_action(
                &ready,
                "android",
                &json!({
                    "type": "setPermission",
                    "deviceId": "emulator-5554",
                    "appId": "com.example.app",
                    "permission": permission,
                    "decision": "grant",
                }),
            );
            assert!(result.is_ok());
            let called: Vec<String> = calls
                .borrow()
                .iter()
                .map(|call| call.args.last().cloned().unwrap_or_default())
                .collect();
            assert_eq!(
                called,
                permissions
                    .iter()
                    .map(|permission| (*permission).to_owned())
                    .collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn reads_the_smallest_ios_text_size_as_small() {
        let (ready, _calls) = make_ready(
            |call| {
                if call.args.join(" ").ends_with("ui SIM-1 content_size") {
                    Response::stdout("extra-small\n")
                } else {
                    Response::code(1)
                }
            },
            default_helpers(),
        );
        let detail = read_device_detail(&ready, "ios", "SIM-1");
        assert_eq!(detail["settings"]["textSize"], "small");
    }

    #[test]
    fn reads_ios_settings_from_simctl_and_the_accessibility_helper() {
        let (ready, _calls) = make_ready(
            |call| {
                let key = call.args.join(" ");
                if key.ends_with("ui SIM-1 appearance") {
                    Response::stdout("dark\n")
                } else if key.ends_with("ui SIM-1 content_size") {
                    Response::stdout("extra-extra-large\n")
                } else if key.ends_with("ui SIM-1 increase_contrast") {
                    Response::stdout("enabled\n")
                } else if key.contains("serve-sim-ax-settings status") {
                    Response::stdout(
                        "{\"reduce-motion\":\"on\",\"reduce-transparency\":\"off\",\"show-borders\":\"off\",\"voiceover\":\"off\",\"liquid-glass\":\"tinted\",\"color-filter\":\"grayscale\"}",
                    )
                } else {
                    Response::code(1)
                }
            },
            default_helpers(),
        );
        let detail = read_device_detail(&ready, "ios", "SIM-1");
        assert_eq!(
            detail["settings"],
            json!({
                "appearance": "dark",
                "textSize": "large",
                "increaseContrast": true,
                "reduceMotion": true,
                "reduceTransparency": false,
                "showBorders": false,
                "voiceOver": false,
                "liquidGlass": "tinted",
                "colorFilter": "grayscale",
            })
        );
    }

    #[test]
    fn degrades_unreadable_values_to_unknown_instead_of_failing() {
        let (ready, _calls) = make_ready(
            |_| Response {
                stdout: String::new(),
                stderr: "boom".to_owned(),
                code: 1,
            },
            default_helpers(),
        );
        let detail = read_device_detail(&ready, "ios", "SIM-1");
        assert_eq!(detail["settings"], json!({}));
        assert_eq!(detail["foregroundApp"], Value::Null);
    }

    #[test]
    fn reads_android_settings_and_the_focused_package() {
        let (ready, _calls) = make_ready(
            |call| {
                let key = call.args.join(" ");
                if key.ends_with("cmd uimode night") {
                    Response::stdout("Night mode: yes\n")
                } else if key.ends_with("font_scale") {
                    Response::stdout("0.85\n")
                } else if key.ends_with("animator_duration_scale") {
                    Response::stdout("0\n")
                } else if key.ends_with("wifi_on") {
                    Response::stdout("1\n")
                } else if key.ends_with("dumpsys window") {
                    Response::stdout(
                        "  mFocusedApp=ActivityRecord{155579877 u0 com.example.app/.MainActivity t15}\n  mCurrentFocus=Window{1a2b u0 com.example.app/com.example.app.MainActivity}\n",
                    )
                } else {
                    Response::code(1)
                }
            },
            default_helpers(),
        );
        let detail = read_device_detail(&ready, "android", "emulator-5554");
        assert_eq!(
            detail["settings"],
            json!({
                "appearance": "dark",
                "textSize": "small",
                "reduceMotion": true,
                "networkEnabled": true,
            })
        );
        assert_eq!(detail["foregroundApp"], json!({"id": "com.example.app"}));
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    #[test]
    fn decode_ax_status_parses_string_records_and_rejects_other_shapes() {
        let parsed = decode_ax_status(r#"{"reduce-motion":"on","show-borders":"off"}"#)
            .expect("decode record");
        assert_eq!(parsed.get("reduce-motion").map(String::as_str), Some("on"));
        assert_eq!(parsed.get("show-borders").map(String::as_str), Some("off"));
        assert!(decode_ax_status("not json").is_err());
        assert!(decode_ax_status(r#"{"voiceover":true}"#).is_err());
        assert!(decode_ax_status("[1]").is_err());
    }

    #[test]
    fn encode_push_payload_serializes_records_and_rejects_non_objects() {
        let encoded =
            encode_push_payload(&json!({"aps": {"alert": "on"}})).expect("encode payload");
        assert_eq!(encoded, r#"{"aps":{"alert":"on"}}"#);
        assert!(encode_push_payload(&json!(["aps"])).is_err());
        assert!(encode_push_payload(&json!("aps")).is_err());
    }

    #[test]
    fn supports_action_checks_platform_action_and_toggle_setting() {
        assert!(supports_action("ios", &json!({"type": "setAppearance"})));
        assert!(!supports_action("android", &json!({"type": "sendPush"})));
        assert!(!supports_action("ios", &json!({"type": "setOrientation"})));
        assert!(supports_action(
            "android",
            &json!({"type": "setOrientation"})
        ));
        assert!(supports_action(
            "ios",
            &json!({"type": "setToggle", "setting": "increaseContrast"})
        ));
        assert!(supports_action(
            "ios",
            &json!({"type": "setToggle", "setting": "voiceOver"})
        ));
        assert!(supports_action(
            "android",
            &json!({"type": "setToggle", "setting": "networkEnabled"})
        ));
        assert!(supports_action(
            "android",
            &json!({"type": "setToggle", "setting": "reduceMotion"})
        ));
        assert!(!supports_action(
            "ios",
            &json!({"type": "setToggle", "setting": "networkEnabled"})
        ));
        assert!(!supports_action(
            "android",
            &json!({"type": "setToggle", "setting": "voiceOver"})
        ));
        assert!(!supports_action("ios", &json!({"type": "unknown"})));
        assert!(!supports_action("ios", &json!({})));
    }

    #[test]
    fn text_sizes_cover_ios_and_android_branches() {
        assert_eq!(
            IOS_TEXT_SIZES,
            &[
                ("small", "small"),
                ("default", "large"),
                ("large", "extra-extra-large"),
                ("extra-large", "accessibility-large"),
            ]
        );
        assert_eq!(
            ANDROID_TEXT_SIZES,
            &[
                ("small", "0.85"),
                ("default", "1.0"),
                ("large", "1.15"),
                ("extra-large", "1.3"),
            ]
        );
        assert_eq!(text_size_from_ios("small"), "small");
        assert_eq!(text_size_from_ios("large"), "default");
        assert_eq!(text_size_from_ios("extra-extra-large"), "large");
        assert_eq!(text_size_from_ios("accessibility-large"), "extra-large");
        assert_eq!(text_size_from_ios("accessibility"), "extra-large");
        assert_eq!(text_size_from_ios("extra-small"), "small");
        assert_eq!(text_size_from_ios("medium"), "small");
        assert_eq!(text_size_from_ios("extra-large"), "large");
        assert_eq!(text_size_from_ios("default"), "default");

        assert_eq!(text_size_from_android(0.9), "small");
        assert_eq!(text_size_from_android(0.85), "small");
        assert_eq!(text_size_from_android(1.0), "default");
        assert_eq!(text_size_from_android(1.1), "large");
        assert_eq!(text_size_from_android(1.15), "large");
        assert_eq!(text_size_from_android(1.25), "extra-large");
        assert_eq!(text_size_from_android(1.3), "extra-large");
    }

    #[test]
    fn action_toggle_permission_and_orientation_tables_match_the_ts_constants() {
        assert_eq!(
            IOS_ACTIONS,
            &[
                "setAppearance",
                "setTextSize",
                "setToggle",
                "setLiquidGlass",
                "setColorFilter",
                "setLocation",
                "clearLocation",
                "setPermission",
                "openUrl",
                "launchApp",
                "terminateApp",
                "sendPush",
            ]
        );
        assert_eq!(
            ANDROID_ACTIONS,
            &[
                "setAppearance",
                "setTextSize",
                "setToggle",
                "setOrientation",
                "setLocation",
                "clearLocation",
                "setPermission",
                "openUrl",
                "launchApp",
                "terminateApp",
            ]
        );
        assert_eq!(
            IOS_TOGGLES,
            &[
                "reduceMotion",
                "increaseContrast",
                "reduceTransparency",
                "showBorders",
                "voiceOver",
            ]
        );
        assert_eq!(ANDROID_TOGGLES, &["reduceMotion", "networkEnabled"]);
        assert_eq!(
            IOS_TOGGLE_OPTIONS,
            &[
                ("reduceMotion", "reduce-motion"),
                ("increaseContrast", "increase-contrast"),
                ("reduceTransparency", "reduce-transparency"),
                ("showBorders", "show-borders"),
                ("voiceOver", "voiceover"),
            ]
        );
        assert_eq!(
            IOS_TCC_SERVICES,
            &[
                ("camera", "camera"),
                ("microphone", "microphone"),
                ("photos", "photos"),
                ("contacts", "contacts"),
                ("calendar", "calendar"),
                ("reminders", "reminders"),
                ("motion", "motion"),
                ("media-library", "media-library"),
                ("faceid", "faceid"),
            ]
        );
        assert_eq!(
            ANDROID_PERMISSIONS,
            &[
                ("camera", &["android.permission.CAMERA"][..]),
                ("microphone", &["android.permission.RECORD_AUDIO"][..]),
                (
                    "photos",
                    &[
                        "android.permission.READ_MEDIA_IMAGES",
                        "android.permission.READ_EXTERNAL_STORAGE",
                    ][..],
                ),
                (
                    "contacts",
                    &[
                        "android.permission.READ_CONTACTS",
                        "android.permission.WRITE_CONTACTS",
                    ][..],
                ),
                (
                    "calendar",
                    &[
                        "android.permission.READ_CALENDAR",
                        "android.permission.WRITE_CALENDAR",
                    ][..],
                ),
                (
                    "location",
                    &[
                        "android.permission.ACCESS_FINE_LOCATION",
                        "android.permission.ACCESS_COARSE_LOCATION",
                    ][..],
                ),
                (
                    "notifications",
                    &["android.permission.POST_NOTIFICATIONS"][..],
                ),
                ("motion", &["android.permission.ACTIVITY_RECOGNITION"][..]),
            ]
        );
        assert_eq!(
            ANDROID_GRAVITY,
            &[
                ("portrait", "0:9.81:0"),
                ("landscape_left", "9.81:0:0"),
                ("portrait_upside_down", "0:-9.81:0"),
                ("landscape_right", "-9.81:0:0"),
            ]
        );
        assert_eq!(
            ANDROID_ROTATION,
            &[
                ("portrait", "0"),
                ("landscape_left", "1"),
                ("portrait_upside_down", "2"),
                ("landscape_right", "3"),
            ]
        );
        assert_eq!(
            ANDROID_LANDSCAPE_NATIVE_ROTATION,
            &[
                ("portrait", "landscape_right"),
                ("landscape_left", "portrait"),
                ("portrait_upside_down", "landscape_left"),
                ("landscape_right", "portrait_upside_down"),
            ]
        );
    }

    #[test]
    fn landscape_native_uses_the_last_size_match() {
        assert!(!is_landscape_native(None));
        assert!(!is_landscape_native(Some("")));
        assert!(is_landscape_native(Some("Physical size: 2560x1600")));
        assert!(!is_landscape_native(Some("Physical size: 1600x2560")));
        assert!(is_landscape_native(Some(
            "Physical size: 1080x1920\nOverride size: 1920x1080"
        )));
        assert!(!is_landscape_native(Some("size: 2560")));
    }
}
