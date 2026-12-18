#![allow(dead_code)]

use std::net::{IpAddr, Ipv4Addr};

use serde_json::{Map, Value};
use sha2::{Digest, Sha256};

pub const SESSION_COOKIE_NAME: &str = "t3_session";

fn is_js_trim_char(value: char) -> bool {
    matches!(
        value,
        '\u{0009}' // TAB
        | '\u{000A}' // LF
        | '\u{000B}' // VT
        | '\u{000C}' // FF
        | '\u{000D}' // CR
        | '\u{0020}' // SPACE
        | '\u{00A0}' // NBSP
        | '\u{1680}'
        | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}' // BOM
    )
}

pub fn js_trim(value: &str) -> &str {
    value.trim_matches(is_js_trim_char)
}

/// The ported `normalizeHostname` from `hostClassification.ts`; `ortresd` does not depend on
/// `ortres-shared`, where that port lives.
fn normalize_hostname(host: &str) -> String {
    let lowered = host.to_lowercase();
    let without_leading = lowered.strip_prefix('[').unwrap_or(&lowered);
    let without_trailing = without_leading.strip_suffix(']').unwrap_or(without_leading);
    without_trailing.trim_end_matches('.').to_string()
}

fn sha256_hex_prefix(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    digest
        .iter()
        .take(6)
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub fn resolve_session_cookie_name(
    mode: &str,
    port: u16,
    host: Option<&str>,
    instance_key: &str,
    environment_id: &str,
    development: bool,
) -> String {
    if mode == "desktop" {
        return format!("{SESSION_COOKIE_NAME}_{port}");
    }
    let remote = !development && is_remote_reachable_host(host);
    let source = if remote { environment_id } else { instance_key };
    let instance_hash = sha256_hex_prefix(source);
    if remote {
        return format!("{SESSION_COOKIE_NAME}_{instance_hash}");
    }
    format!("{SESSION_COOKIE_NAME}_{port}_{instance_hash}")
}

pub fn resolve_legacy_session_cookie_name(
    mode: &str,
    host: Option<&str>,
    development: bool,
) -> Option<String> {
    (mode == "web" && !development && is_remote_reachable_host(host))
        .then(|| SESSION_COOKIE_NAME.to_string())
}

pub fn loopback_bind_address(host: Option<&str>) -> Option<String> {
    let Some(host) = host else {
        return Some("127.0.0.1".to_string());
    };
    let address = normalize_hostname(host);
    if address == "localhost" {
        return Some("127.0.0.1".to_string());
    }
    if (address.parse::<Ipv4Addr>().is_ok() && address.starts_with("127.")) || address == "::1" {
        return Some(address);
    }
    None
}

pub fn is_remote_reachable_host(host: Option<&str>) -> bool {
    loopback_bind_address(host).is_none()
}

const BASE64_URL_ALPHABET: &[u8; 64] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

pub fn base64_url_encode(input: impl AsRef<[u8]>) -> String {
    let bytes = input.as_ref();
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let first = u32::from(chunk[0]);
        let second = chunk.get(1).copied().map(u32::from).unwrap_or(0);
        let third = chunk.get(2).copied().map(u32::from).unwrap_or(0);
        let combined = (first << 16) | (second << 8) | third;
        out.push(BASE64_URL_ALPHABET[((combined >> 18) & 0x3f) as usize] as char);
        out.push(BASE64_URL_ALPHABET[((combined >> 12) & 0x3f) as usize] as char);
        if chunk.len() > 1 {
            out.push(BASE64_URL_ALPHABET[((combined >> 6) & 0x3f) as usize] as char);
        }
        if chunk.len() > 2 {
            out.push(BASE64_URL_ALPHABET[(combined & 0x3f) as usize] as char);
        }
    }
    out
}

fn base64_url_value(byte: u8) -> Option<u8> {
    match byte {
        b'A'..=b'Z' => Some(byte - b'A'),
        b'a'..=b'z' => Some(byte - b'a' + 26),
        b'0'..=b'9' => Some(byte - b'0' + 52),
        b'-' => Some(62),
        b'_' => Some(63),
        _ => None,
    }
}

pub fn base64_url_decode(input: &str) -> Option<Vec<u8>> {
    let stripped: Vec<u8> = input
        .bytes()
        .filter(|byte| *byte != b'\r' && *byte != b'\n')
        .collect();
    let length = stripped.len();
    let padded = stripped.last() == Some(&b'=');
    if padded {
        if !length.is_multiple_of(4) {
            return None;
        }
    } else if length % 4 == 1 {
        return None;
    }
    let end = if !padded {
        length
    } else if stripped.get(length - 2) == Some(&b'=') {
        length - 2
    } else {
        length - 1
    };
    let mut data_end = end;
    while data_end > 0 && stripped[data_end - 1] == b'=' {
        data_end -= 1;
    }
    if stripped[..data_end]
        .iter()
        .any(|byte| base64_url_value(*byte).is_none())
    {
        return None;
    }
    if stripped[data_end..].iter().any(|byte| *byte != b'=') {
        return None;
    }
    let decoded_length = end * 3 / 4;
    let mut result = Vec::with_capacity(decoded_length);
    let full_end = end & !3;
    let mut index = 0usize;
    while index < full_end {
        let a = base64_url_value(stripped[index])?;
        let b = base64_url_value(stripped[index + 1])?;
        let c = base64_url_value(stripped[index + 2])?;
        let d = base64_url_value(stripped[index + 3])?;
        result.push((a << 2) | (b >> 4));
        result.push((b << 4) | (c >> 2));
        result.push((c << 6) | d);
        index += 4;
    }
    if end > full_end {
        let a = base64_url_value(stripped[full_end])?;
        let b = base64_url_value(stripped[full_end + 1])?;
        result.push((a << 2) | (b >> 4));
        if end - full_end == 3 {
            let c = base64_url_value(stripped[full_end + 2])?;
            result.push((b << 4) | (c >> 2));
        }
    }
    Some(result)
}

pub fn base64_url_decode_utf8(input: &str) -> Option<String> {
    let bytes = base64_url_decode(input)?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn timing_safe_equal_bytes(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let difference = left
        .iter()
        .zip(right)
        .fold(0u8, |accumulated, (a, b)| accumulated | (a ^ b));
    difference == 0
}

pub fn timing_safe_equal_base64_url(left: &str, right: &str) -> bool {
    let (Some(left_bytes), Some(right_bytes)) = (base64_url_decode(left), base64_url_decode(right))
    else {
        return false;
    };
    timing_safe_equal_bytes(&left_bytes, &right_bytes)
}

pub fn normalize_non_empty_string(value: Option<&str>) -> Option<String> {
    let value = value?;
    let trimmed = js_trim(value);
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

pub fn normalize_ip_address(value: Option<&str>) -> Option<String> {
    let normalized = normalize_non_empty_string(value)?;
    Some(match normalized.strip_prefix("::ffff:") {
        Some(rest) => rest.to_string(),
        None => normalized,
    })
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|needle| haystack.contains(needle))
}

fn contains_followed_by_slash(haystack: &str, token: &str) -> bool {
    let mut start = 0usize;
    while let Some(offset) = haystack[start..].find(token) {
        let after = start + offset + token.len();
        if haystack.as_bytes().get(after) == Some(&b'/') {
            return true;
        }
        if after >= haystack.len() {
            break;
        }
        start = after;
    }
    false
}

fn contains_edge_token(haystack: &str) -> bool {
    let mut start = 0usize;
    while let Some(offset) = haystack[start..].find("edg") {
        let after = start + offset + 3;
        let token_end = if haystack[after..].starts_with("ios") {
            after + 3
        } else if haystack[after..].starts_with('e') || haystack[after..].starts_with('a') {
            after + 1
        } else {
            after
        };
        if haystack.as_bytes().get(token_end) == Some(&b'/') {
            return true;
        }
        if after >= haystack.len() {
            break;
        }
        start = after;
    }
    false
}

pub fn infer_device_type(user_agent: Option<&str>) -> &'static str {
    let Some(user_agent) = user_agent.filter(|value| !value.is_empty()) else {
        return "unknown";
    };
    let normalized = user_agent.to_lowercase();
    if contains_any(
        &normalized,
        &["bot", "crawler", "spider", "slurp", "curl", "wget"],
    ) {
        return "bot";
    }
    if contains_any(&normalized, &["ipad", "tablet"]) {
        return "tablet";
    }
    if contains_any(&normalized, &["iphone", "mobile"]) {
        return "mobile";
    }
    "desktop"
}

pub fn infer_browser(user_agent: Option<&str>) -> Option<&'static str> {
    let user_agent = user_agent.filter(|value| !value.is_empty())?;
    let normalized = user_agent.to_lowercase();
    if contains_edge_token(&normalized) {
        return Some("Edge");
    }
    if contains_followed_by_slash(&normalized, "opr")
        || contains_followed_by_slash(&normalized, "opios")
    {
        return Some("Opera");
    }
    if contains_followed_by_slash(&normalized, "firefox")
        || contains_followed_by_slash(&normalized, "fxios")
    {
        return Some("Firefox");
    }
    if contains_followed_by_slash(&normalized, "electron") {
        return Some("Electron");
    }
    if contains_followed_by_slash(&normalized, "chrome")
        || contains_followed_by_slash(&normalized, "crios")
    {
        return Some("Chrome");
    }
    if contains_followed_by_slash(&normalized, "safari")
        && !contains_followed_by_slash(&normalized, "chrome")
    {
        return Some("Safari");
    }
    None
}

pub fn infer_os(user_agent: Option<&str>) -> Option<&'static str> {
    let user_agent = user_agent.filter(|value| !value.is_empty())?;
    let normalized = user_agent.to_lowercase();
    if contains_any(&normalized, &["iphone", "ipad", "ipod"]) {
        return Some("iOS");
    }
    if normalized.contains("android") {
        return Some("Android");
    }
    if contains_any(&normalized, &["mac os x", "macintosh"]) {
        return Some("macOS");
    }
    if normalized.contains("windows nt") {
        return Some("Windows");
    }
    if normalized.contains("linux") {
        return Some("Linux");
    }
    None
}

pub fn read_remote_address_from_source(source: &Value) -> Option<String> {
    let candidate = source.as_object()?;
    let socket_address = candidate
        .get("socket")
        .and_then(Value::as_object)
        .and_then(|socket| socket.get("remoteAddress"));
    let remote_address = match socket_address {
        Some(value) if !value.is_null() => Some(value),
        _ => candidate.get("remoteAddress"),
    };
    normalize_ip_address(remote_address.and_then(Value::as_str))
}

pub fn is_loopback_ip_address(address: &str) -> bool {
    (address.parse::<Ipv4Addr>().is_ok() && address.starts_with("127.")) || address == "::1"
}

pub fn resolve_client_ip_address(request: &Value) -> Option<String> {
    let peer = read_remote_address_from_source(request.get("source").unwrap_or(&Value::Null))?;
    if !is_loopback_ip_address(&peer) {
        return Some(peer);
    }
    let forwarded = request
        .get("headers")
        .and_then(Value::as_object)
        .and_then(|headers| headers.get("x-forwarded-for"))
        .and_then(Value::as_str)
        .and_then(|value| value.split(',').next_back())
        .and_then(|value| normalize_ip_address(Some(value)));
    match forwarded {
        Some(forwarded) if forwarded.parse::<IpAddr>().is_ok() => Some(forwarded),
        _ => Some(peer),
    }
}

pub fn derive_auth_client_metadata(request: &Value, presented: Option<&Value>) -> Value {
    let headers = request.get("headers").and_then(Value::as_object);
    let user_agent = normalize_non_empty_string(
        headers
            .and_then(|headers| headers.get("user-agent"))
            .and_then(Value::as_str),
    );
    let ip_address = resolve_client_ip_address(request);
    let presented = presented.and_then(Value::as_object);
    let os = match presented
        .and_then(|value| value.get("os"))
        .and_then(Value::as_str)
    {
        Some(os) => Some(os.to_string()),
        None => infer_os(user_agent.as_deref()).map(str::to_string),
    };
    let browser = infer_browser(user_agent.as_deref());
    let label = presented
        .and_then(|value| value.get("label"))
        .and_then(Value::as_str)
        .filter(|label| !label.is_empty());
    let device_type = presented
        .and_then(|value| value.get("deviceType"))
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| infer_device_type(user_agent.as_deref()).to_string());

    let mut metadata = Map::new();
    if let Some(label) = label {
        metadata.insert("label".to_string(), Value::String(label.to_string()));
    }
    if let Some(ip_address) = ip_address.filter(|value| !value.is_empty()) {
        metadata.insert("ipAddress".to_string(), Value::String(ip_address));
    }
    if let Some(user_agent) = user_agent.filter(|value| !value.is_empty()) {
        metadata.insert("userAgent".to_string(), Value::String(user_agent));
    }
    metadata.insert("deviceType".to_string(), Value::String(device_type));
    if let Some(os) = os.filter(|value| !value.is_empty()) {
        metadata.insert("os".to_string(), Value::String(os));
    }
    if let Some(browser) = browser {
        metadata.insert("browser".to_string(), Value::String(browser.to_string()));
    }
    Value::Object(metadata)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    fn cookie_has_hash(cookie: &str, prefix: &str) -> bool {
        let Some(rest) = cookie.strip_prefix(prefix) else {
            return false;
        };
        rest.len() == 12
            && rest
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    }

    #[test]
    fn labels_electron_user_agents_as_electron_instead_of_chrome() {
        let metadata = derive_auth_client_metadata(
            &json!({
                "headers": {
                    "user-agent": "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) t3code/0.0.15 Chrome/136.0.7103.93 Electron/36.3.2 Safari/537.36",
                },
                "source": {
                    "remoteAddress": "::ffff:127.0.0.1",
                },
            }),
            None,
        );
        assert_eq!(metadata.get("browser"), Some(&json!("Electron")));
        assert_eq!(metadata.get("deviceType"), Some(&json!("desktop")));
        assert_eq!(metadata.get("ipAddress"), Some(&json!("127.0.0.1")));
        assert_eq!(metadata.get("os"), Some(&json!("macOS")));
    }

    #[test]
    fn records_the_forwarded_client_address_of_a_request_proxied_by_tailscale_serve() {
        let metadata = derive_auth_client_metadata(
            &json!({
                "headers": {
                    "x-forwarded-for": "100.64.0.2",
                    "x-forwarded-host": "host-a.tailnet-name.ts.net",
                    "x-forwarded-proto": "https",
                },
                "source": {"remoteAddress": "127.0.0.1"},
            }),
            None,
        );
        assert_eq!(metadata.get("ipAddress"), Some(&json!("100.64.0.2")));

        let direct = derive_auth_client_metadata(
            &json!({
                "headers": {"x-forwarded-for": "100.64.0.2"},
                "source": {"remoteAddress": "192.168.1.20"},
            }),
            None,
        );
        assert_eq!(direct.get("ipAddress"), Some(&json!("192.168.1.20")));
    }

    #[test]
    fn labels_edge_on_android_by_its_own_browser_token() {
        let metadata = derive_auth_client_metadata(
            &json!({
                "headers": {
                    "user-agent": "Mozilla/5.0 (Linux; Android 14; Pixel 8) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/129.0.0.0 Mobile Safari/537.36 EdgA/129.0.0.0",
                },
                "source": {},
            }),
            None,
        );
        assert_eq!(metadata.get("browser"), Some(&json!("Edge")));
    }

    #[test]
    fn labels_edge_on_ios_by_its_own_browser_token() {
        let metadata = derive_auth_client_metadata(
            &json!({
                "headers": {
                    "user-agent": "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 EdgiOS/129.0.2792.84 Mobile/15E148 Safari/605.1.15",
                },
                "source": {},
            }),
            None,
        );
        assert_eq!(metadata.get("browser"), Some(&json!("Edge")));
    }

    #[test]
    fn labels_firefox_on_ios_by_its_own_browser_token() {
        let metadata = derive_auth_client_metadata(
            &json!({
                "headers": {
                    "user-agent": "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) FxiOS/131.0 Mobile/15E148 Safari/605.1.15",
                },
                "source": {},
            }),
            None,
        );
        assert_eq!(metadata.get("browser"), Some(&json!("Firefox")));
    }

    #[test]
    fn labels_opera_on_ios_by_its_own_browser_token() {
        let metadata = derive_auth_client_metadata(
            &json!({
                "headers": {
                    "user-agent": "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 OPiOS/5.0.0 Mobile/15E148 Safari/605.1.15",
                },
                "source": {},
            }),
            None,
        );
        assert_eq!(metadata.get("browser"), Some(&json!("Opera")));
    }

    #[test]
    fn applies_client_presented_display_identity_without_replacing_transport_metadata() {
        let metadata = derive_auth_client_metadata(
            &json!({
                "headers": {
                    "user-agent": "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 Chrome/136.0.7103.93 Electron/36.3.2 Safari/537.36",
                },
                "source": {
                    "remoteAddress": "::ffff:192.168.213.72",
                },
            }),
            Some(&json!({
                "label": "Ortres Mobile",
                "deviceType": "mobile",
                "os": "iOS",
            })),
        );
        assert_eq!(metadata.get("label"), Some(&json!("Ortres Mobile")));
        assert_eq!(metadata.get("browser"), Some(&json!("Electron")));
        assert_eq!(metadata.get("deviceType"), Some(&json!("mobile")));
        assert_eq!(metadata.get("ipAddress"), Some(&json!("192.168.213.72")));
        assert_eq!(metadata.get("os"), Some(&json!("iOS")));
        let user_agent = metadata
            .get("userAgent")
            .and_then(Value::as_str)
            .expect("user agent");
        assert!(user_agent.contains("Electron/36.3.2"));
    }

    #[test]
    fn isolates_loopback_web_servers_by_port_and_server_state() {
        let first = resolve_session_cookie_name(
            "web",
            5775,
            Some("127.0.0.1"),
            "/tmp/t3-agent-one",
            "environment-one",
            true,
        );
        let second = resolve_session_cookie_name(
            "web",
            5775,
            Some("127.0.0.1"),
            "/tmp/t3-agent-two",
            "environment-two",
            true,
        );
        assert!(cookie_has_hash(&first, "t3_session_5775_"));
        assert!(cookie_has_hash(&second, "t3_session_5775_"));
        assert_ne!(first, second);
    }

    #[test]
    fn isolates_remote_web_servers_by_server_state() {
        let first = resolve_session_cookie_name(
            "web",
            3773,
            Some("192.168.1.50"),
            "/srv/t3-one",
            "environment-one",
            false,
        );
        let second = resolve_session_cookie_name(
            "web",
            5775,
            Some("192.168.1.50"),
            "/srv/t3-two",
            "environment-two",
            false,
        );
        assert!(cookie_has_hash(&first, "t3_session_"));
        assert!(cookie_has_hash(&second, "t3_session_"));
        assert_ne!(first, second);
    }

    #[test]
    fn keeps_a_remote_web_server_cookie_stable_across_port_changes() {
        let first = resolve_session_cookie_name(
            "web",
            8080,
            Some("0.0.0.0"),
            "/srv/t3",
            "environment-one",
            false,
        );
        let second = resolve_session_cookie_name(
            "web",
            9090,
            Some("app.example.com"),
            "/srv/t3",
            "environment-one",
            false,
        );
        assert_eq!(first, second);
    }

    #[test]
    fn js_trim_does_not_remove_u0085_next_line() {
        // ECMAScript String.trim() keeps U+0085, while Rust char::is_whitespace() removes it.
        // Regression: normalize_non_empty_string(Some("\u{85}")) must NOT be None.
        assert_eq!(
            normalize_non_empty_string(Some("\u{85}")),
            Some("\u{85}".to_string())
        );
        assert_eq!(
            normalize_non_empty_string(Some(" \u{85} ")),
            Some("\u{85}".to_string())
        );
        // Ensure normal spaces still trimmed
        assert_eq!(
            normalize_non_empty_string(Some("  hello  ")),
            Some("hello".to_string())
        );
        assert_eq!(normalize_non_empty_string(Some("   ")), None);
        // js_trim directly
        assert_eq!(js_trim("\u{85}"), "\u{85}");
        assert_eq!(js_trim(" \u{85} "), "\u{85}");
    }
}
