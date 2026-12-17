#![allow(dead_code)]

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

pub fn is_supported_launcher_protocol_value(value: &serde_json::Value) -> bool {
    matches!(value.as_u64(), Some(3) | Some(4))
}

pub const SERVICE_LAUNCHER_CONTEXT_ENV: &str = "T3_SERVICE_LAUNCHER_CONTEXT";
pub const SERVICE_ENV_FILE: &str = "service.env";
pub const SERVICE_STATE_FILE: &str = "service-state.json";
pub const SERVICE_UNIT_ENV: &str = "T3_BOOT_SERVICE_UNIT";
pub const SERVICE_STOP_MARKER_FILE: &str = ".service-stopping";
pub const SERVICE_RESTART_PENDING_FILE: &str = ".restart-pending";
pub const SERVICE_LAUNCHER_LOCK_FILE: &str = "service-launcher.lock";
pub const SERVICE_SERVING_LOCK_FILE: &str = "service-serving.lock";

pub fn unquote_systemd_value(raw: &str) -> String {
    let mut s = if raw.starts_with('"') && raw.ends_with('"') && raw.len() >= 2 {
        let inner = &raw[1..raw.len() - 1];
        // Replace \" -> ", \\ -> \
        let after_quote = inner.replace("\\\"", "\"");
        after_quote.replace("\\\\", "\\")
    } else {
        raw.to_string()
    };
    s = s.replace("%%", "%");
    s
}

pub fn unescape_xml_text(value: &str) -> String {
    // Order matches TS: &lt; <, &gt; >, &amp; &
    let step1 = value.replace("&lt;", "<");
    let step2 = step1.replace("&gt;", ">");
    step2.replace("&amp;", "&")
}

pub fn unquote_windows_argument(raw: &str) -> String {
    let unescaped = unescape_xml_text(raw);
    // Replace trailing backslashes: (\\+)$ -> slashes.slice(len/2)
    // Find trailing backslashes
    let bytes = unescaped.as_bytes();
    let mut count = 0usize;
    for &b in bytes.iter().rev() {
        if b == b'\\' {
            count += 1;
        } else {
            break;
        }
    }
    if count == 0 {
        return unescaped;
    }
    let keep = count / 2;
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
        let slice = &task_xml[start..end];
        return slice.contains("<Enabled>false</Enabled>");
    }
    false
}

pub fn encode_service_task(task_xml: &str) -> Vec<u8> {
    // UTF-16LE with BOM: \uFEFF + taskXml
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
        // UTF-16LE
        let mut units = Vec::new();
        let mut i = 2;
        while i + 1 < bytes.len() {
            let lo = bytes[i] as u16;
            let hi = bytes[i + 1] as u16;
            units.push(lo | (hi << 8));
            i += 2;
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
    task_xml.replace(
        "  </Settings>",
        "    <Enabled>false</Enabled>\n  </Settings>",
    )
}

fn is_js_space(character: char) -> bool {
    character.is_whitespace() || character == '\u{feff}'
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
    // Systemd: ^Environment=name=(.*)$ multiline
    for line in contents.lines() {
        let prefix = format!("Environment={name}=");
        if let Some(rest) = line.strip_prefix(&prefix) {
            return Some(unquote_systemd_value(rest.trim()));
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
    // Find controlDirectory where directory starts with "/" ends with "/systemd/user.control" and unitPath includes directory without ".control"
    for dir in unit_path {
        if dir.starts_with('/') && dir.ends_with("/systemd/user.control") {
            let without_control = &dir[..dir.len() - ".control".len()];
            if unit_path.iter().any(|d| d == without_control) {
                return Some(without_control.to_string());
            }
        }
    }
    None
}

pub fn service_unit_log_path_of(contents: &str) -> Option<String> {
    for line in contents.lines() {
        if let Some(rest) = line.strip_prefix("StandardOutput=append:") {
            return Some(unquote_systemd_value(rest.trim()));
        }
    }
    // plist <key>StandardOutPath</key> <string>
    find_plist_string(contents, "StandardOutPath", false)
}

pub fn service_unit_program_of(contents: &str) -> Option<String> {
    for line in contents.lines() {
        if let Some(rest) = line.strip_prefix("ExecStart=") {
            // TS: /^ExecStart=("(?:\\.|[^"\\])*"|\S+)/m
            let trimmed = rest.trim();
            if let Some(stripped) = trimmed.strip_prefix('"') {
                // Find matching quote handling escaped chars (simplified: find closing unescaped quote)
                let mut escaped = false;
                for (idx, ch) in stripped.char_indices() {
                    if escaped {
                        escaped = false;
                        continue;
                    }
                    if ch == '\\' {
                        escaped = true;
                    } else if ch == '"' {
                        let raw = &trimmed[..idx + 2]; // include both quotes
                        return Some(unquote_systemd_value(raw));
                    }
                }
                // fallback: take whole line as quoted
                return Some(unquote_systemd_value(trimmed));
            } else {
                // \S+
                let token = trimmed.split_whitespace().next()?;
                return Some(unquote_systemd_value(token));
            }
        }
    }
    // plist ProgramArguments array first string
    if let Some(plist) = find_plist_string(contents, "ProgramArguments", true) {
        return Some(plist);
    }
    // task <Arguments>--headless "([^"]*)"
    if let Some(args_pos) = contents.find("<Arguments>") {
        let args = &contents[args_pos..];
        if let Some(headless_pos) = args.find("--headless") {
            let after = &args[headless_pos + "--headless".len()..];
            if let Some(q1) = after.find('"') {
                let after_q1 = &after[q1 + 1..];
                if let Some(q2) = after_q1.find('"') {
                    let raw = &after_q1[..q2];
                    return Some(unquote_windows_argument(raw));
                }
            }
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
    pub status: String, // "pending"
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

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;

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
        assert!(is_supported_launcher_protocol_value(&serde_json::json!(3)));
        assert!(!is_supported_launcher_protocol_value(&serde_json::json!(2)));
    }

    #[test]
    fn unquote_systemd() {
        assert_eq!(unquote_systemd_value("\"foo\""), "foo");
        assert_eq!(unquote_systemd_value("\"a\\\"b\""), "a\"b");
        assert_eq!(unquote_systemd_value("\"a\\\\b\""), "a\\b");
        assert_eq!(unquote_systemd_value("a%%b"), "a%b");
        assert_eq!(unquote_systemd_value("\"a%%b\""), "a%b");
        assert_eq!(unquote_systemd_value("plain"), "plain");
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
        assert_eq!(unquote_windows_argument("C:\\path\\"), "C:\\path");
        // \\ -> \ (one kept)
        assert_eq!(unquote_windows_argument("C:\\path\\\\"), "C:\\path\\");
        // \\\\ -> \\ (two kept)
        assert_eq!(unquote_windows_argument("C:\\path\\\\\\\\"), "C:\\path\\\\");
        // xml unescape + trailing slashes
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
        let disabled = super::disabled_service_task(enabled);
        assert!(disabled.contains("<Enabled>false</Enabled>"));
        let already = "<Task><Settings><Enabled>false</Enabled></Settings></Task>";
        assert_eq!(super::disabled_service_task(already), already);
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
        // Trailing backslash halved -> "C:\Users\test"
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
        assert_eq!(service_unit_program_of("nothing"), None);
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
        match record {
            ServiceUpdateRecord::Pending(p) => assert_eq!(p.id, "1"),
            _ => assert!(false, "not pending"),
        }
    }
}
