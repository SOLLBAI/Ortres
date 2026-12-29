#![allow(dead_code)]

use serde_json::{Value, json};

pub const SERVICE_LAUNCHER_PROTOCOL: u32 = 4;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum SupportedLauncherProtocol {
    V3 = 3,
    V4 = 4,
}

pub fn is_supported_launcher_protocol(protocol: u32) -> bool {
    matches!(protocol, 3 | 4)
}

fn supported_protocol_of(value: &Value) -> Option<SupportedLauncherProtocol> {
    let number = value.as_number()?;
    let integer = number.as_u64().or_else(|| {
        let float = number.as_f64()?;
        if float.is_finite() && float >= 0.0 && float.fract() == 0.0 && float <= u64::MAX as f64 {
            Some(float as u64)
        } else {
            None
        }
    })?;
    match integer {
        3 => Some(SupportedLauncherProtocol::V3),
        4 => Some(SupportedLauncherProtocol::V4),
        _ => None,
    }
}

fn is_supported_launcher_protocol_value(value: &Value) -> bool {
    supported_protocol_of(value).is_some()
}

fn json_number_is(value: &Value, target: u64) -> bool {
    let Some(number) = value.as_number() else {
        return false;
    };
    number.as_u64() == Some(target) || number.as_f64() == Some(target as f64)
}

pub const SERVICE_LAUNCHER_CONTEXT_ENV: &str = "T3_SERVICE_LAUNCHER_CONTEXT";
pub const SERVICE_ENV_FILE: &str = "service.env";
pub const SERVICE_STATE_FILE: &str = "service-state.json";
pub const SERVICE_UNIT_ENV: &str = "T3_BOOT_SERVICE_UNIT";
pub const SERVICE_STOP_MARKER_FILE: &str = ".service-stopping";
pub const SERVICE_RESTART_PENDING_FILE: &str = ".restart-pending";
pub const SERVICE_LAUNCHER_LOCK_FILE: &str = "service-launcher.lock";
pub const SERVICE_SERVING_LOCK_FILE: &str = "service-serving.lock";
/// Of the ortresd beside a Node server, in the folder of the database.
pub const ORTRESD_LOCK_FILE: &str = "ortresd-owner.sqlite";
pub const ORCHESTRATION_LOCK_FILE: &str = "orchestration-owner.sqlite";
pub const AUTH_LOCK_FILE: &str = "auth-owner.sqlite";

pub fn unquote_systemd_value(raw: &str) -> String {
    let mut s = if raw.starts_with('"') && raw.ends_with('"') {
        let inner = if raw.len() >= 2 {
            &raw[1..raw.len() - 1]
        } else {
            ""
        };
        inner.replace("\\\"", "\"").replace("\\\\", "\\")
    } else {
        raw.to_string()
    };
    s = s.replace("%%", "%");
    s
}

pub fn unescape_xml_text(value: &str) -> String {
    value
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

pub fn unquote_windows_argument(raw: &str) -> String {
    let unescaped = unescape_xml_text(raw);
    let bytes = unescaped.as_bytes();
    let mut count = 0usize;
    for &byte in bytes.iter().rev() {
        if byte == b'\\' {
            count += 1;
        } else {
            break;
        }
    }
    if count == 0 {
        return unescaped;
    }
    let keep = count.div_ceil(2);
    let prefix_len = unescaped.len() - count;
    let mut result = unescaped[..prefix_len].to_string();
    for _ in 0..keep {
        result.push('\\');
    }
    result
}

pub fn service_task_is_disabled(task_xml: &str) -> bool {
    if let Some(start) = task_xml.find("<Settings>")
        && let Some(end_rel) = task_xml[start..].find("</Settings>")
    {
        let end = start + end_rel + "</Settings>".len();
        return task_xml[start..end].contains("<Enabled>false</Enabled>");
    }
    false
}

pub fn encode_service_task(task_xml: &str) -> Vec<u8> {
    let mut out = Vec::with_capacity(2 + task_xml.encode_utf16().count() * 2);
    out.push(0xFF);
    out.push(0xFE);
    for unit in task_xml.encode_utf16() {
        out.push((unit & 0xFF) as u8);
        out.push((unit >> 8) as u8);
    }
    out
}

pub fn decode_service_unit(bytes: &[u8]) -> String {
    if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xFE {
        let mut units = Vec::new();
        let mut index = 2;
        while index + 1 < bytes.len() {
            let low = u16::from(bytes[index]);
            let high = u16::from(bytes[index + 1]);
            units.push(low | (high << 8));
            index += 2;
        }
        String::from_utf16_lossy(&units)
    } else {
        String::from_utf8_lossy(bytes).into_owned()
    }
}

pub fn disabled_service_task(task_xml: &str) -> String {
    if service_task_is_disabled(task_xml) {
        return task_xml.to_string();
    }
    task_xml.replacen(
        "  </Settings>",
        "    <Enabled>false</Enabled>\n  </Settings>",
        1,
    )
}

fn is_js_space(character: char) -> bool {
    matches!(
        character,
        '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200a}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202f}'
                | '\u{205f}'
                | '\u{3000}'
                | '\u{feff}'
    )
}

fn js_trim(value: &str) -> &str {
    value.trim_matches(is_js_space)
}

fn find_plist_string(contents: &str, name: &str, through_array: bool) -> Option<String> {
    let key_tag = format!("<key>{name}</key>");
    let mut search_start = 0usize;
    while let Some(rel) = contents[search_start..].find(&key_tag) {
        let after_key_start = search_start + rel + key_tag.len();
        let after_key = contents[after_key_start..].trim_start_matches(is_js_space);
        let after_array = if through_array {
            let Some(rest) = after_key.strip_prefix("<array>") else {
                search_start = after_key_start;
                continue;
            };
            rest.trim_start_matches(is_js_space)
        } else {
            after_key
        };
        let Some(rest) = after_array.strip_prefix("<string>") else {
            search_start = after_key_start;
            continue;
        };
        let Some(lt_rel) = rest.find('<') else {
            search_start = after_key_start;
            continue;
        };
        if rest[lt_rel..].starts_with("</string>") {
            return Some(unescape_xml_text(&rest[..lt_rel]));
        }
        search_start = after_key_start;
    }
    None
}

pub fn service_unit_environment_value_of(contents: &str, name: &str) -> Option<String> {
    for line in contents.lines() {
        let prefix = format!("Environment={name}=");
        if let Some(rest) = line.strip_prefix(&prefix) {
            return Some(unquote_systemd_value(js_trim(rest)));
        }
    }
    find_plist_string(contents, name, false)
}

pub fn service_unit_base_dir_of(contents: &str) -> Option<String> {
    if let Some(unix) = service_unit_environment_value_of(contents, "ORTRES_HOME") {
        return Some(unix);
    }
    const MARKER: &str = " \"--base-dir\" \"";
    let mut search_start = 0usize;
    while let Some(tag_rel) = contents[search_start..].find("<Arguments>") {
        let tag_end = search_start + tag_rel + "<Arguments>".len();
        let segment_end = contents[tag_end..]
            .find('<')
            .map_or(contents.len(), |rel| tag_end + rel);
        let segment = &contents[tag_end..segment_end];
        let mut from_end = segment.len();
        while let Some(marker_rel) = segment[..from_end].rfind(MARKER) {
            let capture_start = marker_rel + MARKER.len();
            if let Some(close_rel) = segment[capture_start..].find('"') {
                let raw = &segment[capture_start..capture_start + close_rel];
                return Some(unquote_windows_argument(raw));
            }
            if marker_rel == 0 {
                break;
            }
            from_end = marker_rel;
        }
        search_start = tag_end;
    }
    None
}

pub fn systemd_unit_directory_of(unit_path: &[String]) -> Option<String> {
    for directory in unit_path {
        if directory.starts_with('/') && directory.ends_with("/systemd/user.control") {
            let without_control = &directory[..directory.len() - ".control".len()];
            if unit_path.iter().any(|entry| entry == without_control) {
                return Some(without_control.to_string());
            }
        }
    }
    None
}

pub fn service_unit_log_path_of(contents: &str) -> Option<String> {
    for line in contents.lines() {
        if let Some(rest) = line.strip_prefix("StandardOutput=append:") {
            return Some(unquote_systemd_value(js_trim(rest)));
        }
    }
    find_plist_string(contents, "StandardOutPath", false)
}

fn first_js_token(text: &str) -> Option<&str> {
    let trimmed = text.trim_start_matches(is_js_space);
    if trimmed.is_empty() {
        return None;
    }
    let end = trimmed.find(is_js_space).unwrap_or(trimmed.len());
    Some(&trimmed[..end])
}

pub fn service_unit_program_of(contents: &str) -> Option<String> {
    for line in contents.lines() {
        if let Some(rest) = line.strip_prefix("ExecStart=") {
            if let Some(stripped) = rest.strip_prefix('"') {
                let mut escaped = false;
                for (index, character) in stripped.char_indices() {
                    if escaped {
                        escaped = false;
                        continue;
                    }
                    if character == '\\' {
                        escaped = true;
                    } else if character == '"' {
                        let raw = &rest[..index + 2];
                        return Some(unquote_systemd_value(raw));
                    }
                }
                if let Some(token) = first_js_token(rest) {
                    return Some(unquote_systemd_value(token));
                }
                return None;
            }
            if rest.chars().next().is_some_and(|c| !is_js_space(c))
                && let Some(token) = first_js_token(rest)
            {
                return Some(unquote_systemd_value(token));
            }
        }
    }
    if let Some(plist) = find_plist_string(contents, "ProgramArguments", true) {
        return Some(plist);
    }
    const TASK_HEADLESS: &str = "<Arguments>--headless \"";
    if let Some(start) = contents.find(TASK_HEADLESS) {
        let after = &contents[start + TASK_HEADLESS.len()..];
        if let Some(close) = after.find('"') {
            return Some(unquote_windows_argument(&after[..close]));
        }
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingServiceUpdate {
    pub id: String,
    pub from_version: String,
    pub target_version: String,
    pub db_path: String,
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceUpdateRecord {
    Pending(PendingServiceUpdate),
    Committed {
        id: String,
        from_version: String,
        target_version: String,
        status: String,
        reason: Option<String>,
    },
    RolledBack {
        id: String,
        from_version: String,
        target_version: String,
        status: String,
        reason: Option<String>,
    },
    Failed {
        id: String,
        from_version: String,
        target_version: String,
        status: String,
        reason: Option<String>,
    },
}

#[allow(clippy::wrong_self_convention)]
impl ServiceUpdateRecord {
    fn status(&self) -> &str {
        match self {
            ServiceUpdateRecord::Pending(pending) => &pending.status,
            ServiceUpdateRecord::Committed { status, .. }
            | ServiceUpdateRecord::RolledBack { status, .. }
            | ServiceUpdateRecord::Failed { status, .. } => status,
        }
    }

    fn from_version(&self) -> &str {
        match self {
            ServiceUpdateRecord::Pending(pending) => &pending.from_version,
            ServiceUpdateRecord::Committed { from_version, .. }
            | ServiceUpdateRecord::RolledBack { from_version, .. }
            | ServiceUpdateRecord::Failed { from_version, .. } => from_version,
        }
    }

    fn target_version(&self) -> &str {
        match self {
            ServiceUpdateRecord::Pending(pending) => &pending.target_version,
            ServiceUpdateRecord::Committed { target_version, .. }
            | ServiceUpdateRecord::RolledBack { target_version, .. }
            | ServiceUpdateRecord::Failed { target_version, .. } => target_version,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceState {
    pub protocol: u32,
    pub active_version: String,
    pub update: Option<ServiceUpdateRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceLauncherContext {
    pub protocol: SupportedLauncherProtocol,
    pub child_version: String,
    pub update: Option<ServiceUpdateRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceLauncherChildMessage {
    RequestUpdate {
        target_version: String,
        db_path: String,
    },
    Prepared {
        update_id: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceLauncherParentMessage {
    UpdateAccepted { update_id: String },
    UpdateRejected { reason: String },
    Committed { update_id: String },
    Stop,
}

fn is_semver_number(text: &str) -> bool {
    if text == "0" {
        return true;
    }
    let mut bytes = text.bytes();
    match bytes.next() {
        Some(b'1'..=b'9') => {}
        _ => return false,
    }
    bytes.all(|byte| byte.is_ascii_digit())
}

fn is_prerelease_identifier(text: &str) -> bool {
    if is_semver_number(text) {
        return true;
    }
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        && text.bytes().any(|byte| !byte.is_ascii_digit())
}

fn is_build_identifier(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
}

pub fn is_exact_service_version(version: &str) -> bool {
    let without_build = match version.split_once('+') {
        Some((core, build)) => {
            if build.is_empty() || !build.split('.').all(is_build_identifier) {
                return false;
            }
            core
        }
        None => version,
    };
    let (core, prerelease) = match without_build.split_once('-') {
        Some((core, prerelease)) => (core, Some(prerelease)),
        None => (without_build, None),
    };
    let mut parts = core.split('.');
    let Some(major) = parts.next() else {
        return false;
    };
    let Some(minor) = parts.next() else {
        return false;
    };
    let Some(patch) = parts.next() else {
        return false;
    };
    if parts.next().is_some()
        || !is_semver_number(major)
        || !is_semver_number(minor)
        || !is_semver_number(patch)
    {
        return false;
    }
    if let Some(prerelease) = prerelease
        && (prerelease.is_empty() || !prerelease.split('.').all(is_prerelease_identifier))
    {
        return false;
    }
    true
}

fn parse_version_for_compare(version: &str) -> (Vec<&str>, Vec<&str>) {
    let without_build = match version.split_once('+') {
        Some((core, _)) => core,
        None => version,
    };
    let (core, prerelease) = match without_build.split_once('-') {
        Some((core, prerelease)) => (core, Some(prerelease)),
        None => (without_build, None),
    };
    let mut parts = core.split('.');
    let major = parts.next().unwrap_or("0");
    let minor = parts.next().unwrap_or("0");
    let patch = parts.next().unwrap_or("0");
    let prerelease_parts = prerelease
        .map(|value| value.split('.').collect())
        .unwrap_or_default();
    (vec![major, minor, patch], prerelease_parts)
}

fn is_digits(text: &str) -> bool {
    !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit())
}

fn canonical_decimal(text: &str) -> String {
    let trimmed = text.trim().trim_start_matches('0');
    if trimmed.is_empty() {
        "0".to_string()
    } else {
        trimmed.to_string()
    }
}

fn compare_decimal_strings(left: &str, right: &str) -> i32 {
    let left = canonical_decimal(left);
    let right = canonical_decimal(right);
    match left.len().cmp(&right.len()).then_with(|| left.cmp(&right)) {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}

pub fn compare_exact_service_versions(left: &str, right: &str) -> i32 {
    let (left_core, left_prerelease) = parse_version_for_compare(left);
    let (right_core, right_prerelease) = parse_version_for_compare(right);
    for index in 0..3 {
        let x = left_core.get(index).copied().unwrap_or("0");
        let y = right_core.get(index).copied().unwrap_or("0");
        let comparison = compare_decimal_strings(x, y);
        if comparison != 0 {
            return comparison;
        }
    }
    if left_prerelease.is_empty() || right_prerelease.is_empty() {
        return match (left_prerelease.is_empty(), right_prerelease.is_empty()) {
            (true, true) => 0,
            (true, false) => 1,
            (false, true) => -1,
            _ => 0,
        };
    }
    let count = left_prerelease.len().max(right_prerelease.len());
    for index in 0..count {
        let x = left_prerelease.get(index).copied();
        let y = right_prerelease.get(index).copied();
        let (Some(x), Some(y)) = (x, y) else {
            return if x.is_none() { -1 } else { 1 };
        };
        if x == y {
            continue;
        }
        let x_numeric = is_digits(x);
        let y_numeric = is_digits(y);
        if x_numeric && y_numeric {
            return if compare_decimal_strings(x, y) < 0 {
                -1
            } else {
                1
            };
        }
        if x_numeric != y_numeric {
            return if x_numeric { -1 } else { 1 };
        }
        return if x < y { -1 } else { 1 };
    }
    0
}

fn decode_service_update(value: &Value) -> Option<ServiceUpdateRecord> {
    let Value::Object(object) = value else {
        return None;
    };
    let id = match object.get("id") {
        Some(Value::String(text)) if !js_trim(text).is_empty() => text.clone(),
        _ => return None,
    };
    let from_version = match object.get("fromVersion") {
        Some(Value::String(text)) if is_exact_service_version(text) => text.clone(),
        _ => return None,
    };
    let target_version = match object.get("targetVersion") {
        Some(Value::String(text)) if is_exact_service_version(text) => text.clone(),
        _ => return None,
    };
    let status = match object.get("status") {
        Some(Value::String(text)) => text.clone(),
        _ => return None,
    };
    if status == "pending" {
        let db_path = match object.get("dbPath") {
            Some(Value::String(text)) if !js_trim(text).is_empty() => text.clone(),
            _ => return None,
        };
        return Some(ServiceUpdateRecord::Pending(PendingServiceUpdate {
            id,
            from_version,
            target_version,
            db_path,
            status,
        }));
    }
    if status == "committed" || status == "rolled-back" || status == "failed" {
        let reason = match object.get("reason") {
            None => None,
            Some(Value::String(text)) if !js_trim(text).is_empty() => Some(text.clone()),
            Some(_) => return None,
        };
        if status == "committed" {
            return Some(ServiceUpdateRecord::Committed {
                id,
                from_version,
                target_version,
                status,
                reason,
            });
        }
        if status == "rolled-back" {
            return Some(ServiceUpdateRecord::RolledBack {
                id,
                from_version,
                target_version,
                status,
                reason,
            });
        }
        return Some(ServiceUpdateRecord::Failed {
            id,
            from_version,
            target_version,
            status,
            reason,
        });
    }
    None
}

pub fn decode_service_state(value: &Value) -> Option<ServiceState> {
    let Value::Object(object) = value else {
        return None;
    };
    if !object
        .get("protocol")
        .is_some_and(|protocol| supported_protocol_of(protocol).is_some())
    {
        return None;
    }
    let active_version = match object.get("activeVersion") {
        Some(Value::String(text)) if is_exact_service_version(text) => text.clone(),
        _ => return None,
    };
    let update = match object.get("update") {
        None => None,
        Some(raw) => Some(decode_service_update(raw)?),
    };
    if let Some(update) = &update {
        if compare_exact_service_versions(update.target_version(), update.from_version()) <= 0 {
            return None;
        }
        let status = update.status();
        if status == "pending" && update.from_version() != active_version.as_str() {
            return None;
        }
        if status == "committed" && update.target_version() != active_version.as_str() {
            return None;
        }
        if (status == "rolled-back" || status == "failed")
            && update.from_version() != active_version.as_str()
        {
            return None;
        }
    }
    Some(ServiceState {
        protocol: SERVICE_LAUNCHER_PROTOCOL,
        active_version,
        update,
    })
}

pub fn parse_service_state(value: &str) -> Option<ServiceState> {
    let parsed: Value = serde_json::from_str(value).ok()?;
    decode_service_state(&parsed)
}

pub fn parse_legacy_service_state(value: &str) -> Option<Value> {
    let parsed: Value = serde_json::from_str(value).ok()?;
    let Value::Object(object) = &parsed else {
        return None;
    };
    if object.len() != 2
        || !object
            .get("protocol")
            .is_some_and(|protocol| json_number_is(protocol, 2))
    {
        return None;
    }
    let active_version = match object.get("activeVersion") {
        Some(Value::String(text)) if is_exact_service_version(text) => text,
        _ => return None,
    };
    Some(json!({
        "protocol": 2,
        "activeVersion": active_version.clone(),
    }))
}

pub fn service_state_has_pending_update(value: &str) -> bool {
    let Ok(parsed) = serde_json::from_str::<Value>(value) else {
        return false;
    };
    let Value::Object(object) = &parsed else {
        return false;
    };
    let Some(Value::Object(update)) = object.get("update") else {
        return false;
    };
    update.get("status").and_then(Value::as_str) == Some("pending")
}

pub fn service_state_active_version(value: &str) -> Option<String> {
    let parsed: Value = serde_json::from_str(value).ok()?;
    let Value::Object(object) = &parsed else {
        return None;
    };
    match object.get("activeVersion") {
        Some(Value::String(text)) if is_exact_service_version(text) => Some(text.clone()),
        _ => None,
    }
}

pub fn decode_service_launcher_context(value: &str) -> Option<ServiceLauncherContext> {
    let parsed: Value = serde_json::from_str(value).ok()?;
    let Value::Object(object) = &parsed else {
        return None;
    };
    let protocol = supported_protocol_of(object.get("protocol")?)?;
    let child_version = match object.get("childVersion") {
        Some(Value::String(text)) if is_exact_service_version(text) => text.clone(),
        _ => return None,
    };
    let update = match object.get("update") {
        None => None,
        Some(raw) => Some(decode_service_update(raw)?),
    };
    let selected_version = match &update {
        Some(update) => match update.status() {
            "pending" | "committed" => update.target_version(),
            "rolled-back" | "failed" => update.from_version(),
            _ => return None,
        },
        None => child_version.as_str(),
    };
    if child_version != selected_version {
        return None;
    }
    Some(ServiceLauncherContext {
        protocol,
        child_version,
        update,
    })
}

pub fn decode_service_launcher_child_message(value: &Value) -> Option<ServiceLauncherChildMessage> {
    let Value::Object(object) = value else {
        return None;
    };
    let message_type = match object.get("type") {
        Some(Value::String(text)) => text.as_str(),
        _ => return None,
    };
    if message_type == "request-update" {
        let target_version = match object.get("targetVersion") {
            Some(Value::String(text)) => text.clone(),
            _ => return None,
        };
        let db_path = match object.get("dbPath") {
            Some(Value::String(text)) => text.clone(),
            _ => return None,
        };
        return Some(ServiceLauncherChildMessage::RequestUpdate {
            target_version,
            db_path,
        });
    }
    if message_type == "prepared" {
        let update_id = match object.get("updateId") {
            Some(Value::String(text)) => text.clone(),
            _ => return None,
        };
        return Some(ServiceLauncherChildMessage::Prepared { update_id });
    }
    None
}

pub fn decode_service_launcher_parent_message(
    value: &Value,
) -> Option<ServiceLauncherParentMessage> {
    let Value::Object(object) = value else {
        return None;
    };
    let message_type = match object.get("type") {
        Some(Value::String(text)) => text.as_str(),
        _ => return None,
    };
    if message_type == "update-rejected"
        && let Some(Value::String(reason)) = object.get("reason")
    {
        return Some(ServiceLauncherParentMessage::UpdateRejected {
            reason: reason.clone(),
        });
    }
    if message_type == "update-accepted"
        && let Some(Value::String(update_id)) = object.get("updateId")
    {
        return Some(ServiceLauncherParentMessage::UpdateAccepted {
            update_id: update_id.clone(),
        });
    }
    if message_type == "stop" {
        return Some(ServiceLauncherParentMessage::Stop);
    }
    if message_type == "committed"
        && let Some(Value::String(update_id)) = object.get("updateId")
    {
        return Some(ServiceLauncherParentMessage::Committed {
            update_id: update_id.clone(),
        });
    }
    None
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn constants_match_ts() {
        assert_eq!(SERVICE_LAUNCHER_PROTOCOL, 4);
        assert_eq!(SERVICE_LAUNCHER_CONTEXT_ENV, "T3_SERVICE_LAUNCHER_CONTEXT");
        assert_eq!(SERVICE_ENV_FILE, "service.env");
        assert_eq!(SERVICE_STATE_FILE, "service-state.json");
        assert_eq!(SERVICE_UNIT_ENV, "T3_BOOT_SERVICE_UNIT");
        assert_eq!(SERVICE_STOP_MARKER_FILE, ".service-stopping");
        assert_eq!(SERVICE_RESTART_PENDING_FILE, ".restart-pending");
        assert_eq!(SERVICE_LAUNCHER_LOCK_FILE, "service-launcher.lock");
        assert_eq!(SERVICE_SERVING_LOCK_FILE, "service-serving.lock");
    }

    #[test]
    fn supported_protocol() {
        assert!(is_supported_launcher_protocol(3));
        assert!(is_supported_launcher_protocol(4));
        assert!(!is_supported_launcher_protocol(2));
        assert!(!is_supported_launcher_protocol(5));
        assert!(is_supported_launcher_protocol_value(&json!(3)));
        assert!(is_supported_launcher_protocol_value(&json!(3.0)));
        assert!(!is_supported_launcher_protocol_value(&json!(2)));
        assert!(!is_supported_launcher_protocol_value(&json!("3")));
    }

    #[test]
    fn unquote_systemd() {
        assert_eq!(unquote_systemd_value("\"foo\""), "foo");
        assert_eq!(unquote_systemd_value("\"a\\\"b\""), "a\"b");
        assert_eq!(unquote_systemd_value("\"a\\\\b\""), "a\\b");
        assert_eq!(unquote_systemd_value("a%%b"), "a%b");
        assert_eq!(unquote_systemd_value("\"a%%b\""), "a%b");
        assert_eq!(unquote_systemd_value("plain"), "plain");
        assert_eq!(unquote_systemd_value("\""), "");
    }

    #[test]
    fn unescape_xml() {
        assert_eq!(unescape_xml_text("&lt;tag&gt;"), "<tag>");
        assert_eq!(unescape_xml_text("&amp;"), "&");
        assert_eq!(unescape_xml_text("&lt;&amp;&gt;"), "<&>");
        assert_eq!(unescape_xml_text("no escape"), "no escape");
    }

    #[test]
    fn unquote_windows() {
        assert_eq!(unquote_windows_argument("C:\\path"), "C:\\path");
        assert_eq!(unquote_windows_argument("C:\\path\\"), "C:\\path\\");
        assert_eq!(unquote_windows_argument("C:\\path\\\\"), "C:\\path\\");
        assert_eq!(unquote_windows_argument("C:\\path\\\\\\"), "C:\\path\\\\");
        assert_eq!(unquote_windows_argument("C:\\path\\\\\\\\"), "C:\\path\\\\");
        assert_eq!(unquote_windows_argument("&lt;path&gt;\\\\"), "<path>\\");
    }

    #[test]
    fn task_is_disabled() {
        let disabled =
            "<Settings><IdleSettings>...</IdleSettings><Enabled>false</Enabled></Settings>";
        assert!(service_task_is_disabled(disabled));
        let enabled = "<Settings><Enabled>true</Enabled></Settings>";
        assert!(!service_task_is_disabled(enabled));
        let no_settings = "<Task></Task>";
        assert!(!service_task_is_disabled(no_settings));
    }

    #[test]
    fn encode_decode_service_unit() {
        let xml = "<Task>hello</Task>";
        let encoded = encode_service_task(xml);
        assert_eq!(encoded[0], 0xFF);
        assert_eq!(encoded[1], 0xFE);
        let decoded = decode_service_unit(&encoded);
        assert_eq!(decoded, xml);

        let utf8_bytes = b"<Task>utf8</Task>";
        let decoded = decode_service_unit(utf8_bytes);
        assert_eq!(decoded, "<Task>utf8</Task>");
    }

    #[test]
    fn disabled_service_task_encodes() {
        let enabled = "<Task>\n  <Settings>\n  </Settings>\n</Task>";
        let disabled = disabled_service_task(enabled);
        assert!(disabled.contains("<Enabled>false</Enabled>"));
        let already = "<Task><Settings><Enabled>false</Enabled></Settings></Task>";
        assert_eq!(disabled_service_task(already), already);
    }

    #[test]
    fn disabled_service_task_replaces_only_first_closing_settings() {
        let task = "<Task>\n  <Settings>\n  </Settings>\n  <Other>  </Settings></Other>\n</Task>";
        assert_eq!(
            disabled_service_task(task),
            "<Task>\n  <Settings>\n    <Enabled>false</Enabled>\n  </Settings>\n  <Other>  </Settings></Other>\n</Task>"
        );
    }

    #[test]
    fn env_value_of() {
        let systemd = "Environment=ORTRES_HOME=/home/user\nOther=line";
        assert_eq!(
            service_unit_environment_value_of(systemd, "ORTRES_HOME"),
            Some("/home/user".to_string())
        );
        let quoted = "Environment=ORTRES_HOME=\"/home/user\"\n";
        assert_eq!(
            service_unit_environment_value_of(quoted, "ORTRES_HOME"),
            Some("/home/user".to_string())
        );
        let plist = "<key>ORTRES_HOME</key><string>/Users/test</string>";
        assert_eq!(
            service_unit_environment_value_of(plist, "ORTRES_HOME"),
            Some("/Users/test".to_string())
        );
        let plist_escaped = "<key>ORTRES_HOME</key><string>&lt;home&gt;</string>";
        assert_eq!(
            service_unit_environment_value_of(plist_escaped, "ORTRES_HOME"),
            Some("<home>".to_string())
        );
        assert_eq!(
            service_unit_environment_value_of("nothing", "ORTRES_HOME"),
            None
        );
    }

    #[test]
    fn base_dir_of() {
        let systemd = "Environment=ORTRES_HOME=/home/user\n";
        assert_eq!(
            service_unit_base_dir_of(systemd),
            Some("/home/user".to_string())
        );
        let task = r#"<Task><Actions><Exec><Arguments>"bin" "--base-dir" "C:\Users\test\"</Arguments></Exec></Actions></Task>"#;
        let base = service_unit_base_dir_of(task);
        assert!(base.is_some());
    }

    #[test]
    fn base_dir_of_reads_quoted_argument_pair_after_headless() {
        let task = r#"<Arguments>--headless "node" "--base-dir" "C:/data"</Arguments>"#;
        assert_eq!(service_unit_base_dir_of(task), Some("C:/data".to_string()));
    }

    #[test]
    fn plist_values_must_follow_their_key_with_only_whitespace() {
        assert_eq!(
            service_unit_environment_value_of(
                "<key>ORTRES_HOME</key><key>other</key><string>wrong</string>",
                "ORTRES_HOME",
            ),
            None
        );
        assert_eq!(
            service_unit_environment_value_of(
                "<key>ORTRES_HOME</key>\n\t<string>/home/user</string>",
                "ORTRES_HOME",
            ),
            Some("/home/user".to_string())
        );
        assert_eq!(
            service_unit_log_path_of(
                "<key>StandardOutPath</key><key>other</key><string>/tmp/wrong</string>",
            ),
            None
        );
        assert_eq!(
            service_unit_program_of(
                "<key>ProgramArguments</key><key>other</key><array><string>/wrong</string></array>",
            ),
            None
        );
        assert_eq!(
            service_unit_program_of(
                "<key>ProgramArguments</key>\n<array>\n<string>/bin/ortresd</string></array>",
            ),
            Some("/bin/ortresd".to_string())
        );
    }

    #[test]
    fn systemd_unit_dir() {
        let unit_path = vec![
            "/etc/systemd/user".to_string(),
            "/etc/systemd/user.control".to_string(),
            "/home/user/.config/systemd/user".to_string(),
        ];
        assert_eq!(
            systemd_unit_directory_of(&unit_path),
            Some("/etc/systemd/user".to_string())
        );
        let no_match = vec!["/etc/systemd/user".to_string()];
        assert_eq!(systemd_unit_directory_of(&no_match), None);
    }

    #[test]
    fn log_path_of() {
        let systemd = "StandardOutput=append:/var/log/service.log\n";
        assert_eq!(
            service_unit_log_path_of(systemd),
            Some("/var/log/service.log".to_string())
        );
        let quoted = "StandardOutput=append:\"/var/log/service.log\"\n";
        assert_eq!(
            service_unit_log_path_of(quoted),
            Some("/var/log/service.log".to_string())
        );
        let plist = "<key>StandardOutPath</key><string>/tmp/log</string>";
        assert_eq!(
            service_unit_log_path_of(plist),
            Some("/tmp/log".to_string())
        );
        assert_eq!(service_unit_log_path_of("nothing"), None);
    }

    #[test]
    fn program_of() {
        let systemd = "ExecStart=/usr/bin/ortresd --headless\n";
        assert_eq!(
            service_unit_program_of(systemd),
            Some("/usr/bin/ortresd".to_string())
        );
        let systemd_quoted = "ExecStart=\"/usr/bin/ortresd\" --headless\n";
        assert_eq!(
            service_unit_program_of(systemd_quoted),
            Some("/usr/bin/ortresd".to_string())
        );
        let plist =
            "<key>ProgramArguments</key><array><string>/usr/local/bin/ortresd</string></array>";
        assert_eq!(
            service_unit_program_of(plist),
            Some("/usr/local/bin/ortresd".to_string())
        );
        let task =
            r#"<Task><Arguments>--headless "C:\Program Files\ortresd.exe"</Arguments></Task>"#;
        assert_eq!(
            service_unit_program_of(task),
            Some("C:\\Program Files\\ortresd.exe".to_string())
        );
        let task_with_other_arguments =
            r#"<Task><Arguments>other --headless "node"</Arguments></Task>"#;
        assert_eq!(service_unit_program_of(task_with_other_arguments), None);
        assert_eq!(service_unit_program_of("nothing"), None);
        // Regression: U+0085 is NOT whitespace in JS \S+, Rust split_whitespace treats it as whitespace.
        // ExecStart=/bin/a\u{85}b should return full /bin/a\u{85}b, not /bin/a
        let systemd_u0085 = "ExecStart=/bin/a\u{85}b\n";
        assert_eq!(
            service_unit_program_of(systemd_u0085),
            Some("/bin/a\u{85}b".to_string())
        );
    }

    #[test]
    fn exact_service_versions() {
        for version in [
            "0.0.0",
            "1.2.3",
            "1.0.0-alpha",
            "1.0.0-alpha.1",
            "1.0.0-0.3.7",
            "1.0.0-x.7.z.92",
            "1.0.0-alpha+001",
            "1.0.0+20130313144700",
            "1.0.0-beta+exp.sha.5114f85",
            "1.0.0-rc.1+build.1",
            "999999999999999999999999.0.0",
        ] {
            assert!(is_exact_service_version(version), "{version}");
        }
        for version in [
            "",
            "1",
            "1.2",
            "1.2.3.4",
            "01.2.3",
            "1.02.3",
            "1.2.03",
            "1.2.3-",
            "1.2.3-01",
            "1.2.3-01.a",
            "1.2.3+",
            "1.2.3+a..b",
            "1.2.3+build+extra",
            "v1.2.3",
            "1.2.3-alpha_beta",
        ] {
            assert!(!is_exact_service_version(version), "{version}");
        }
    }

    #[test]
    fn compares_exact_service_versions() {
        assert_eq!(compare_exact_service_versions("1.0.0", "1.0.0"), 0);
        assert_eq!(compare_exact_service_versions("1.0.0", "2.0.0"), -1);
        assert_eq!(compare_exact_service_versions("2.0.0", "1.0.0"), 1);
        assert_eq!(compare_exact_service_versions("1.10.0", "1.2.0"), 1);
        assert_eq!(compare_exact_service_versions("1.0.0+1", "1.0.0+2"), 0);
        assert_eq!(compare_exact_service_versions("1.0.0", "1.0.0-rc.1"), 1);
        assert_eq!(compare_exact_service_versions("1.0.0-rc.1", "1.0.0"), -1);
        assert_eq!(compare_exact_service_versions("1.0.0-2", "1.0.0-10"), -1);
        assert_eq!(compare_exact_service_versions("1.0.0-1", "1.0.0-alpha"), -1);
        assert_eq!(
            compare_exact_service_versions("1.0.0-alpha", "1.0.0-beta"),
            -1
        );
        assert_eq!(
            compare_exact_service_versions("1.0.0-alpha", "1.0.0-alpha.1"),
            -1
        );
        assert_eq!(compare_exact_service_versions("1", "1.0.0"), 0);
        assert_eq!(
            compare_exact_service_versions(
                "999999999999999999999999.0.0",
                "1000000000000000000000000.0.0"
            ),
            -1
        );
    }

    #[test]
    fn decodes_service_updates() {
        let pending = json!({
            "id": "u1",
            "fromVersion": "1.0.0",
            "targetVersion": "1.0.1",
            "dbPath": "/tmp/db",
            "status": "pending"
        });
        assert_eq!(
            decode_service_update(&pending),
            Some(ServiceUpdateRecord::Pending(PendingServiceUpdate {
                id: "u1".to_string(),
                from_version: "1.0.0".to_string(),
                target_version: "1.0.1".to_string(),
                db_path: "/tmp/db".to_string(),
                status: "pending".to_string(),
            }))
        );
        for invalid in [
            json!({"id": " ", "fromVersion": "1.0.0", "targetVersion": "1.0.1", "dbPath": "/tmp/db", "status": "pending"}),
            json!({"id": "u1", "fromVersion": "1.0.0", "targetVersion": "1.0.1", "dbPath": " ", "status": "pending"}),
            json!({"id": "u1", "fromVersion": "bad", "targetVersion": "1.0.1", "dbPath": "/tmp/db", "status": "pending"}),
            json!({"id": "u1", "fromVersion": "1.0.0", "targetVersion": "bad", "dbPath": "/tmp/db", "status": "pending"}),
            json!({"id": "u1", "fromVersion": "1.0.0", "targetVersion": "1.0.1", "status": "pending"}),
            json!({"id": "u1", "fromVersion": "1.0.0", "targetVersion": "1.0.1", "dbPath": "/tmp/db", "status": "other"}),
            json!(null),
            json!([]),
        ] {
            assert_eq!(decode_service_update(&invalid), None, "{invalid}");
        }

        assert_eq!(
            decode_service_update(&json!({
                "id": "u1",
                "fromVersion": "1.0.0",
                "targetVersion": "1.0.1",
                "status": "committed"
            })),
            Some(ServiceUpdateRecord::Committed {
                id: "u1".to_string(),
                from_version: "1.0.0".to_string(),
                target_version: "1.0.1".to_string(),
                status: "committed".to_string(),
                reason: None,
            })
        );
        assert_eq!(
            decode_service_update(&json!({
                "id": "u1",
                "fromVersion": "1.0.0",
                "targetVersion": "1.0.1",
                "status": "committed",
                "reason": "ok"
            })),
            Some(ServiceUpdateRecord::Committed {
                id: "u1".to_string(),
                from_version: "1.0.0".to_string(),
                target_version: "1.0.1".to_string(),
                status: "committed".to_string(),
                reason: Some("ok".to_string()),
            })
        );
        assert_eq!(
            decode_service_update(&json!({
                "id": "u1",
                "fromVersion": "1.0.0",
                "targetVersion": "1.0.1",
                "status": "rolled-back"
            })),
            Some(ServiceUpdateRecord::RolledBack {
                id: "u1".to_string(),
                from_version: "1.0.0".to_string(),
                target_version: "1.0.1".to_string(),
                status: "rolled-back".to_string(),
                reason: None,
            })
        );
        assert_eq!(
            decode_service_update(&json!({
                "id": "u1",
                "fromVersion": "1.0.0",
                "targetVersion": "1.0.1",
                "status": "failed",
                "reason": "boom"
            })),
            Some(ServiceUpdateRecord::Failed {
                id: "u1".to_string(),
                from_version: "1.0.0".to_string(),
                target_version: "1.0.1".to_string(),
                status: "failed".to_string(),
                reason: Some("boom".to_string()),
            })
        );
        for invalid in [
            json!({"id": "u1", "fromVersion": "1.0.0", "targetVersion": "1.0.1", "status": "committed", "reason": null}),
            json!({"id": "u1", "fromVersion": "1.0.0", "targetVersion": "1.0.1", "status": "committed", "reason": ""}),
            json!({"id": "u1", "fromVersion": "1.0.0", "targetVersion": "1.0.1", "status": "failed", "reason": "  "}),
            json!({"id": "u1", "fromVersion": "1.0.0", "targetVersion": "1.0.1", "status": "failed", "reason": 5}),
        ] {
            assert_eq!(decode_service_update(&invalid), None, "{invalid}");
        }
    }

    #[test]
    fn decodes_service_state_and_validates_update_invariants() {
        assert_eq!(
            decode_service_state(&json!({"protocol": 4, "activeVersion": "1.2.3"})),
            Some(ServiceState {
                protocol: 4,
                active_version: "1.2.3".to_string(),
                update: None,
            })
        );
        assert_eq!(
            decode_service_state(&json!({"protocol": 3, "activeVersion": "1.2.3"}))
                .map(|state| state.protocol),
            Some(SERVICE_LAUNCHER_PROTOCOL)
        );
        assert!(
            decode_service_state(&json!({
                "protocol": 4,
                "activeVersion": "1.0.0",
                "update": {
                    "id": "u1",
                    "fromVersion": "1.0.0",
                    "targetVersion": "1.0.1",
                    "dbPath": "/tmp/db",
                    "status": "pending"
                }
            }))
            .is_some()
        );
        assert!(
            decode_service_state(&json!({
                "protocol": 4,
                "activeVersion": "1.0.1",
                "update": {
                    "id": "u1",
                    "fromVersion": "1.0.0",
                    "targetVersion": "1.0.1",
                    "status": "committed"
                }
            }))
            .is_some()
        );
        assert!(
            decode_service_state(&json!({
                "protocol": 4,
                "activeVersion": "1.0.0",
                "update": {
                    "id": "u1",
                    "fromVersion": "1.0.0",
                    "targetVersion": "1.0.1",
                    "status": "rolled-back"
                }
            }))
            .is_some()
        );
        assert!(
            decode_service_state(&json!({
                "protocol": 4,
                "activeVersion": "1.0.0",
                "update": {
                    "id": "u1",
                    "fromVersion": "1.0.0",
                    "targetVersion": "1.0.1",
                    "status": "failed"
                }
            }))
            .is_some()
        );

        for invalid in [
            json!({"protocol": 2, "activeVersion": "1.2.3"}),
            json!({"protocol": 5, "activeVersion": "1.2.3"}),
            json!({"protocol": "4", "activeVersion": "1.2.3"}),
            json!({"protocol": 4, "activeVersion": "bad"}),
            json!({"protocol": 4, "activeVersion": "1.2.3", "update": null}),
            json!({"protocol": 4, "activeVersion": "1.2.3", "update": {"id": "u1"}}),
            json!({
                "protocol": 4,
                "activeVersion": "1.0.0",
                "update": {"id": "u1", "fromVersion": "1.0.1", "targetVersion": "1.0.0", "dbPath": "/tmp/db", "status": "pending"}
            }),
            json!({
                "protocol": 4,
                "activeVersion": "1.0.1",
                "update": {"id": "u1", "fromVersion": "1.0.0", "targetVersion": "1.0.1", "dbPath": "/tmp/db", "status": "pending"}
            }),
            json!({
                "protocol": 4,
                "activeVersion": "1.0.0",
                "update": {"id": "u1", "fromVersion": "1.0.0", "targetVersion": "1.0.1", "status": "committed"}
            }),
            json!({
                "protocol": 4,
                "activeVersion": "1.0.1",
                "update": {"id": "u1", "fromVersion": "1.0.0", "targetVersion": "1.0.1", "status": "rolled-back"}
            }),
            json!(null),
        ] {
            assert_eq!(decode_service_state(&invalid), None, "{invalid}");
        }
    }

    #[test]
    fn parses_service_state_strings() {
        assert!(parse_service_state(r#"{"protocol":4,"activeVersion":"1.0.0"}"#).is_some());
        assert_eq!(parse_service_state("not json"), None);
        assert_eq!(
            parse_legacy_service_state(r#"{"protocol":2,"activeVersion":"1.0.0"}"#),
            Some(json!({"protocol": 2, "activeVersion": "1.0.0"}))
        );
        assert_eq!(
            parse_legacy_service_state(r#"{"protocol":2.0,"activeVersion":"1.0.0"}"#),
            Some(json!({"protocol": 2, "activeVersion": "1.0.0"}))
        );
        for invalid in [
            r#"{"protocol":2,"activeVersion":"1.0.0","extra":true}"#,
            r#"{"protocol":3,"activeVersion":"1.0.0"}"#,
            r#"{"protocol":2,"activeVersion":"bad"}"#,
            "[]",
            "not json",
        ] {
            assert_eq!(parse_legacy_service_state(invalid), None, "{invalid}");
        }

        assert!(service_state_has_pending_update(
            r#"{"update":{"status":"pending"}}"#
        ));
        assert!(!service_state_has_pending_update(
            r#"{"update":{"status":"committed"}}"#
        ));
        assert!(!service_state_has_pending_update(
            r#"{"update":{"status":1}}"#
        ));
        assert!(!service_state_has_pending_update(r#"{"update":"pending"}"#));
        assert!(!service_state_has_pending_update("[]"));
        assert!(!service_state_has_pending_update("not json"));

        assert_eq!(
            service_state_active_version(r#"{"activeVersion":"1.2.3"}"#),
            Some("1.2.3".to_string())
        );
        assert_eq!(
            service_state_active_version(r#"{"activeVersion":"bad"}"#),
            None
        );
        assert_eq!(service_state_active_version(r#"{"activeVersion":1}"#), None);
        assert_eq!(service_state_active_version("[]"), None);
        assert_eq!(service_state_active_version("not json"), None);
    }

    #[test]
    fn decodes_launcher_contexts() {
        assert_eq!(
            decode_service_launcher_context(r#"{"protocol":3,"childVersion":"1.0.0"}"#),
            Some(ServiceLauncherContext {
                protocol: SupportedLauncherProtocol::V3,
                child_version: "1.0.0".to_string(),
                update: None,
            })
        );
        assert!(decode_service_launcher_context(
            r#"{"protocol":4,"childVersion":"1.0.1","update":{"id":"u1","fromVersion":"1.0.0","targetVersion":"1.0.1","dbPath":"/tmp/db","status":"pending"}}"#
        )
        .is_some());
        assert!(decode_service_launcher_context(
            r#"{"protocol":4,"childVersion":"1.0.1","update":{"id":"u1","fromVersion":"1.0.0","targetVersion":"1.0.1","status":"committed"}}"#
        )
        .is_some());
        assert!(decode_service_launcher_context(
            r#"{"protocol":4,"childVersion":"1.0.0","update":{"id":"u1","fromVersion":"1.0.0","targetVersion":"1.0.1","status":"rolled-back"}}"#
        )
        .is_some());
        assert!(decode_service_launcher_context(
            r#"{"protocol":4,"childVersion":"1.0.0","update":{"id":"u1","fromVersion":"1.0.0","targetVersion":"1.0.1","status":"failed"}}"#
        )
        .is_some());
        for invalid in [
            r#"{"protocol":4,"childVersion":"1.0.0","update":{"id":"u1","fromVersion":"1.0.0","targetVersion":"1.0.1","dbPath":"/tmp/db","status":"pending"}}"#,
            r#"{"protocol":4,"childVersion":"1.0.1","update":{"id":"u1","fromVersion":"1.0.0","targetVersion":"1.0.1","status":"rolled-back"}}"#,
            r#"{"protocol":2,"childVersion":"1.0.0"}"#,
            r#"{"protocol":4,"childVersion":"bad"}"#,
            r#"{"protocol":4,"childVersion":"1.0.0","update":null}"#,
            r#"{"protocol":4,"childVersion":"1.0.0","update":{"id":"u1"}}"#,
            "[]",
            "not json",
        ] {
            assert_eq!(decode_service_launcher_context(invalid), None, "{invalid}");
        }
    }

    #[test]
    fn decodes_launcher_messages() {
        assert_eq!(
            decode_service_launcher_child_message(&json!({
                "type": "request-update",
                "targetVersion": "1.0.1",
                "dbPath": "/tmp/db"
            })),
            Some(ServiceLauncherChildMessage::RequestUpdate {
                target_version: "1.0.1".to_string(),
                db_path: "/tmp/db".to_string(),
            })
        );
        assert_eq!(
            decode_service_launcher_child_message(&json!({
                "type": "prepared",
                "updateId": "u1"
            })),
            Some(ServiceLauncherChildMessage::Prepared {
                update_id: "u1".to_string(),
            })
        );
        for invalid in [
            json!({"type": "request-update", "targetVersion": "1.0.1"}),
            json!({"type": "request-update", "targetVersion": 1, "dbPath": "/tmp/db"}),
            json!({"type": "prepared"}),
            json!({"type": "other"}),
            json!(null),
        ] {
            assert_eq!(decode_service_launcher_child_message(&invalid), None);
        }

        assert_eq!(
            decode_service_launcher_parent_message(&json!({
                "type": "update-rejected",
                "reason": "busy"
            })),
            Some(ServiceLauncherParentMessage::UpdateRejected {
                reason: "busy".to_string(),
            })
        );
        assert_eq!(
            decode_service_launcher_parent_message(&json!({
                "type": "update-accepted",
                "updateId": "u1"
            })),
            Some(ServiceLauncherParentMessage::UpdateAccepted {
                update_id: "u1".to_string(),
            })
        );
        assert_eq!(
            decode_service_launcher_parent_message(&json!({"type": "stop"})),
            Some(ServiceLauncherParentMessage::Stop)
        );
        assert_eq!(
            decode_service_launcher_parent_message(&json!({
                "type": "committed",
                "updateId": "u1"
            })),
            Some(ServiceLauncherParentMessage::Committed {
                update_id: "u1".to_string(),
            })
        );
        for invalid in [
            json!({"type": "update-rejected"}),
            json!({"type": "update-accepted"}),
            json!({"type": "committed"}),
            json!({"type": "other"}),
            json!(null),
        ] {
            assert_eq!(decode_service_launcher_parent_message(&invalid), None);
        }
    }

    #[test]
    fn pending_update_struct() {
        let pending = PendingServiceUpdate {
            id: "1".to_string(),
            from_version: "1.0.0".to_string(),
            target_version: "1.0.1".to_string(),
            db_path: "/tmp/db".to_string(),
            status: "pending".to_string(),
        };
        assert_eq!(pending.status, "pending");
        let record = ServiceUpdateRecord::Pending(pending.clone());
        assert!(matches!(
            record,
            ServiceUpdateRecord::Pending(ref p) if p.id == "1"
        ));
    }
}
