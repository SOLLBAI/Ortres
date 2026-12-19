#![allow(dead_code)]
//! DeviceActions lines 316-574, split from mod.rs (which holds lines 1-315).
use super::{
    ANDROID_GRAVITY, ANDROID_LANDSCAPE_NATIVE_ROTATION, ANDROID_PERMISSIONS, ANDROID_ROTATION,
    ANDROID_TEXT_SIZES, DeviceHostReady, Runner, ax_settings, bool_field, decode_ax_status,
    is_landscape_native, lookup_table, ok, simctl, str_field, text_size_from_android,
    text_size_from_ios, unavailable_error,
};
use serde_json::{Map, Value, json};

pub(super) fn serve_sim_permissions(
    ready: &DeviceHostReady,
    udid: &str,
    decision: &str,
    permission: &str,
    app_id: &str,
) -> Result<String, Value> {
    let Some(cli) = ready.helpers.serve_sim_cli.as_deref() else {
        return Err(unavailable_error("permission", "ios", "helper_missing"));
    };
    let command_args = vec![
        cli.to_owned(),
        "permissions".to_owned(),
        decision.to_owned(),
        permission.to_owned(),
        app_id.to_owned(),
        "-d".to_owned(),
        udid.to_owned(),
    ];
    let result = (ready.run)(&ready.node_path, &command_args, None);
    ok("permission", result)
}

fn adb(run: &Runner, serial: &str, args: &[String], operation: &str) -> Result<String, Value> {
    let mut command_args = vec!["-s".to_owned(), serial.to_owned()];
    command_args.extend(args.iter().cloned());
    let result = run("adb", &command_args, None);
    ok(operation, result)
}

fn android_shell_word(value: &str) -> String {
    let safe = !value.is_empty()
        && value.chars().all(|character| {
            character.is_ascii_alphanumeric()
                || character == '_'
                || matches!(
                    character,
                    '@' | '%' | '+' | '=' | ':' | ',' | '.' | '/' | '-'
                )
        });
    if safe {
        value.to_owned()
    } else {
        format!("'{}'", value.replace('\'', "'\\''"))
    }
}

fn android_shell(
    run: &Runner,
    serial: &str,
    args: &[String],
    operation: &str,
) -> Result<String, Value> {
    let mut command_args = vec!["shell".to_owned()];
    command_args.extend(args.iter().map(|arg| android_shell_word(arg)));
    adb(run, serial, &command_args, operation)
}

fn quiet<T, E>(result: Result<T, E>) -> Option<T> {
    result.ok()
}

pub(super) fn run_android(run: &Runner, input: &Value) -> Result<(), Value> {
    let serial = str_field(input, "deviceId");
    match str_field(input, "type") {
        "setAppearance" => {
            android_shell(
                run,
                serial,
                &[
                    "cmd".to_owned(),
                    "uimode".to_owned(),
                    "night".to_owned(),
                    if str_field(input, "value") == "dark" {
                        "yes"
                    } else {
                        "no"
                    }
                    .to_owned(),
                ],
                "appearance",
            )?;
        }
        "setTextSize" => {
            let value = str_field(input, "value");
            let mapped = lookup_table(ANDROID_TEXT_SIZES, value).unwrap_or(value);
            android_shell(
                run,
                serial,
                &[
                    "settings".to_owned(),
                    "put".to_owned(),
                    "system".to_owned(),
                    "font_scale".to_owned(),
                    mapped.to_owned(),
                ],
                "text size",
            )?;
        }
        "setToggle" => {
            let setting = str_field(input, "setting");
            let value = bool_field(input, "value");
            if setting == "networkEnabled" {
                let state = if value { "enable" } else { "disable" };
                android_shell(
                    run,
                    serial,
                    &["svc".to_owned(), "wifi".to_owned(), state.to_owned()],
                    "network",
                )?;
                android_shell(
                    run,
                    serial,
                    &["svc".to_owned(), "data".to_owned(), state.to_owned()],
                    "network",
                )?;
            } else if setting == "reduceMotion" {
                let scale = if value { "0" } else { "1" };
                for key in [
                    "animator_duration_scale",
                    "transition_animation_scale",
                    "window_animation_scale",
                ] {
                    android_shell(
                        run,
                        serial,
                        &[
                            "settings".to_owned(),
                            "put".to_owned(),
                            "global".to_owned(),
                            key.to_owned(),
                            scale.to_owned(),
                        ],
                        "reduce motion",
                    )?;
                }
            } else {
                return Err(unavailable_error("setToggle", "android", "unsupported"));
            }
        }
        "setOrientation" => {
            let requested = str_field(input, "value");
            let wm_size = quiet(android_shell(
                run,
                serial,
                &["wm".to_owned(), "size".to_owned()],
                "orientation",
            ));
            let rotation = if is_landscape_native(wm_size.as_deref()) {
                lookup_table(ANDROID_LANDSCAPE_NATIVE_ROTATION, requested).unwrap_or(requested)
            } else {
                requested
            };
            if serial.starts_with("emulator-") {
                android_shell(
                    run,
                    serial,
                    &[
                        "settings".to_owned(),
                        "put".to_owned(),
                        "system".to_owned(),
                        "accelerometer_rotation".to_owned(),
                        "1".to_owned(),
                    ],
                    "orientation",
                )?;
                android_shell(
                    run,
                    serial,
                    &[
                        "cmd".to_owned(),
                        "window".to_owned(),
                        "user-rotation".to_owned(),
                        "free".to_owned(),
                    ],
                    "orientation",
                )?;
                let gravity = lookup_table(ANDROID_GRAVITY, rotation).unwrap_or("");
                adb(
                    run,
                    serial,
                    &[
                        "emu".to_owned(),
                        "sensor".to_owned(),
                        "set".to_owned(),
                        "acceleration".to_owned(),
                        gravity.to_owned(),
                    ],
                    "orientation",
                )?;
            } else {
                let rotation_number = lookup_table(ANDROID_ROTATION, rotation).unwrap_or("");
                android_shell(
                    run,
                    serial,
                    &[
                        "cmd".to_owned(),
                        "window".to_owned(),
                        "user-rotation".to_owned(),
                        "lock".to_owned(),
                        rotation_number.to_owned(),
                    ],
                    "orientation",
                )?;
            }
        }
        "setLocation" => {
            let longitude = input
                .get("longitude")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            let latitude = input.get("latitude").and_then(Value::as_f64).unwrap_or(0.0);
            adb(
                run,
                serial,
                &[
                    "emu".to_owned(),
                    "geo".to_owned(),
                    "fix".to_owned(),
                    longitude.to_string(),
                    latitude.to_string(),
                ],
                "location",
            )?;
        }
        "clearLocation" => {}
        "setPermission" => {
            let permission = str_field(input, "permission");
            let Some(permissions) = ANDROID_PERMISSIONS
                .iter()
                .find(|(key, _)| *key == permission)
                .map(|(_, value)| *value)
            else {
                return Err(unavailable_error("permission", "android", "unsupported"));
            };
            let app_id = str_field(input, "appId");
            let verb = if str_field(input, "decision") == "grant" {
                "grant"
            } else {
                "revoke"
            };
            let mut any_success = false;
            let mut first_failure: Option<Value> = None;
            for permission in permissions {
                let result = android_shell(
                    run,
                    serial,
                    &[
                        "pm".to_owned(),
                        verb.to_owned(),
                        app_id.to_owned(),
                        (*permission).to_owned(),
                    ],
                    "permission",
                );
                match result {
                    Ok(_) => any_success = true,
                    Err(error) => {
                        if first_failure.is_none() {
                            first_failure = Some(error);
                        }
                    }
                }
            }
            if let Some(error) = first_failure
                && !any_success
            {
                return Err(error);
            }
        }
        "openUrl" => {
            android_shell(
                run,
                serial,
                &[
                    "am".to_owned(),
                    "start".to_owned(),
                    "-a".to_owned(),
                    "android.intent.action.VIEW".to_owned(),
                    "-d".to_owned(),
                    str_field(input, "url").to_owned(),
                ],
                "open url",
            )?;
        }
        "launchApp" => {
            android_shell(
                run,
                serial,
                &[
                    "monkey".to_owned(),
                    "-p".to_owned(),
                    str_field(input, "appId").to_owned(),
                    "-c".to_owned(),
                    "android.intent.category.LAUNCHER".to_owned(),
                    "1".to_owned(),
                ],
                "launch",
            )?;
        }
        "terminateApp" => {
            android_shell(
                run,
                serial,
                &[
                    "am".to_owned(),
                    "force-stop".to_owned(),
                    str_field(input, "appId").to_owned(),
                ],
                "terminate",
            )?;
        }
        "setLiquidGlass" | "setColorFilter" | "shake" | "sendPush" => {
            return Err(unavailable_error(
                str_field(input, "type"),
                "android",
                "unsupported",
            ));
        }
        _ => {}
    }
    Ok(())
}

fn on_off(value: Option<&str>) -> Option<bool> {
    match value {
        Some("on") => Some(true),
        Some("off") => Some(false),
        _ => None,
    }
}

fn is_color_filter(value: Option<&str>) -> bool {
    matches!(
        value,
        Some("none" | "grayscale" | "red-green" | "green-red" | "blue-yellow")
    )
}

pub(super) fn read_ios(ready: &DeviceHostReady, udid: &str) -> Value {
    let run = ready.run.as_ref();
    let ui_value = |option: &str| -> Option<String> {
        quiet(simctl(
            run,
            udid,
            &["ui".to_owned(), option.to_owned()],
            option,
        ))
        .map(|output| output.trim().to_lowercase())
    };
    let appearance = ui_value("appearance");
    let content_size = ui_value("content_size");
    let contrast = ui_value("increase_contrast");
    let ax_status = ax_settings(ready, udid, &["status".to_owned()])
        .ok()
        .and_then(|text| decode_ax_status(&text).ok());
    let mut settings = Map::new();
    if let Some(appearance) = appearance
        && (appearance == "light" || appearance == "dark")
    {
        settings.insert("appearance".to_owned(), Value::String(appearance));
    }
    if let Some(content_size) = content_size
        && !content_size.is_empty()
    {
        settings.insert(
            "textSize".to_owned(),
            Value::String(text_size_from_ios(&content_size).to_owned()),
        );
    }
    if let Some(contrast) = contrast
        && !contrast.is_empty()
    {
        settings.insert(
            "increaseContrast".to_owned(),
            Value::Bool(contrast == "enabled"),
        );
    }
    if let Some(ax_status) = ax_status {
        if let Some(value) = on_off(ax_status.get("reduce-motion").map(String::as_str)) {
            settings.insert("reduceMotion".to_owned(), Value::Bool(value));
        }
        if let Some(value) = on_off(ax_status.get("reduce-transparency").map(String::as_str)) {
            settings.insert("reduceTransparency".to_owned(), Value::Bool(value));
        }
        if let Some(value) = on_off(ax_status.get("show-borders").map(String::as_str)) {
            settings.insert("showBorders".to_owned(), Value::Bool(value));
        }
        if let Some(value) = on_off(ax_status.get("voiceover").map(String::as_str)) {
            settings.insert("voiceOver".to_owned(), Value::Bool(value));
        }
        if let Some(value) = ax_status.get("liquid-glass").map(String::as_str)
            && (value == "clear" || value == "tinted")
        {
            settings.insert("liquidGlass".to_owned(), Value::String(value.to_owned()));
        }
        let color_filter = ax_status.get("color-filter").map(String::as_str);
        if is_color_filter(color_filter)
            && let Some(value) = color_filter
        {
            settings.insert("colorFilter".to_owned(), Value::String(value.to_owned()));
        }
    }
    json!({"settings": Value::Object(settings), "foregroundApp": Value::Null})
}

fn focused_app_id(focus: &str) -> Option<String> {
    for (start, _) in focus.char_indices() {
        let Some(rest) = focus.get(start..) else {
            continue;
        };
        let Some(after_m) = rest
            .strip_prefix("mCurrentFocus=")
            .or_else(|| rest.strip_prefix("mFocusedApp="))
        else {
            continue;
        };
        let word_len = after_m
            .bytes()
            .take_while(|byte| byte.is_ascii_alphanumeric() || *byte == b'_')
            .count();
        if word_len == 0 {
            continue;
        }
        let Some(after_brace) = after_m
            .get(word_len..)
            .and_then(|value| value.strip_prefix('{'))
        else {
            continue;
        };
        let token_len = after_brace.bytes().take_while(|byte| *byte != b' ').count();
        let Some(after_token) = after_brace.get(token_len..) else {
            continue;
        };
        let Some(after_u) = after_token.strip_prefix(" u") else {
            continue;
        };
        let digits = after_u.bytes().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            continue;
        }
        let Some(after_digits) = after_u.get(digits..) else {
            continue;
        };
        let Some(after_space) = after_digits.strip_prefix(' ') else {
            continue;
        };
        let id_len = after_space
            .bytes()
            .take_while(|byte| *byte != b'/' && *byte != b' ')
            .count();
        if id_len == 0 {
            continue;
        }
        if after_space.as_bytes().get(id_len) == Some(&b'/')
            && let Some(id) = after_space.get(..id_len)
        {
            return Some(id.to_owned());
        }
    }
    None
}

pub(super) fn read_android(run: &Runner, serial: &str) -> Value {
    let shell = |args: &[&str]| -> Option<String> {
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let operation = args.first().cloned().unwrap_or_else(|| "shell".to_owned());
        let mut full = vec!["shell".to_owned()];
        full.extend(args);
        quiet(adb(run, serial, &full, &operation)).map(|output| output.trim().to_owned())
    };
    let night = shell(&["cmd", "uimode", "night"]);
    let font_scale = shell(&["settings", "get", "system", "font_scale"]);
    let animator = shell(&["settings", "get", "global", "animator_duration_scale"]);
    let wifi = shell(&["settings", "get", "global", "wifi_on"]);
    let focus = shell(&["dumpsys", "window"]);
    let scale = match font_scale.as_deref() {
        Some(value) if !value.is_empty() && value != "null" => {
            value.parse::<f64>().unwrap_or(f64::NAN)
        }
        _ => f64::NAN,
    };
    let focused = focus.as_deref().and_then(focused_app_id);
    let mut settings = Map::new();
    if let Some(night) = night.as_deref() {
        if night.contains("yes") {
            settings.insert("appearance".to_owned(), Value::String("dark".to_owned()));
        } else if night.contains("no") {
            settings.insert("appearance".to_owned(), Value::String("light".to_owned()));
        }
    }
    if scale.is_finite() {
        settings.insert(
            "textSize".to_owned(),
            Value::String(text_size_from_android(scale).to_owned()),
        );
    }
    if let Some(animator) = animator.as_deref()
        && animator != "null"
    {
        settings.insert(
            "reduceMotion".to_owned(),
            Value::Bool(animator.parse::<f64>().unwrap_or(f64::NAN) == 0.0),
        );
    }
    if let Some(wifi) = wifi.as_deref()
        && (wifi == "1" || wifi == "0")
    {
        settings.insert("networkEnabled".to_owned(), Value::Bool(wifi == "1"));
    }
    let foreground = match focused {
        Some(id) => json!({"id": id}),
        None => Value::Null,
    };
    json!({"settings": Value::Object(settings), "foregroundApp": foreground})
}
