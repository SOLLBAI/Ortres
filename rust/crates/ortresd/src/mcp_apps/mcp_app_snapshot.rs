#![allow(dead_code)]

//! MCP app snapshot helpers ported from `apps/server/src/mcpApps/McpAppSnapshot.ts`.

use std::path::{Component, Path, PathBuf};

use serde_json::{Map, Value};
use uuid::Uuid;

const MCP_APP_MIME_TYPE: &str = "text/html;profile=mcp-app";
const MCP_APP_RESOURCE_SCHEME: &str = "ui://";
pub(crate) const MCP_APP_MAX_HTML_BYTES: usize = 5 * 1024 * 1024;

const ATTACHMENT_ID_THREAD_SEGMENT_MAX_CHARS: usize = 80;
const PENDING_ATTACHMENT_THREAD_SEGMENT: &str = "pending";

const MAX_DOMAINS: usize = 32;
const MAX_DOMAIN_LENGTH: usize = 256;

const PERMISSION_KEYS: [&str; 4] = ["camera", "microphone", "geolocation", "clipboardWrite"];

fn is_js_whitespace(character: char) -> bool {
    matches!(
        character,
        '\u{0009}'..='\u{000D}'
            | '\u{0020}'
            | '\u{00A0}'
            | '\u{1680}'
            | '\u{2000}'..='\u{200A}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202F}'
            | '\u{205F}'
            | '\u{3000}'
            | '\u{FEFF}'
    )
}

fn js_trim(text: &str) -> &str {
    text.trim_matches(is_js_whitespace)
}

fn encoder(text: &str) -> Vec<u8> {
    text.as_bytes().to_vec()
}

fn to_safe_thread_attachment_segment(thread_id: &str) -> Option<String> {
    let lowered = js_trim(thread_id).to_lowercase();
    let mut replaced = String::with_capacity(lowered.len());
    let mut in_separator = false;
    for character in lowered.chars() {
        let allowed = character.is_ascii_lowercase()
            || character.is_ascii_digit()
            || character == '_'
            || character == '-';
        if allowed {
            replaced.push(character);
            in_separator = false;
        } else if !in_separator {
            replaced.push('-');
            in_separator = true;
        }
    }
    let mut collapsed = String::with_capacity(replaced.len());
    let mut previous_dash = false;
    for character in replaced.chars() {
        if character == '-' {
            if !previous_dash {
                collapsed.push('-');
            }
            previous_dash = true;
        } else {
            collapsed.push(character);
            previous_dash = false;
        }
    }
    let trimmed_edges = collapsed.trim_matches(|character| character == '-' || character == '_');
    let short: String = trimmed_edges
        .chars()
        .take(ATTACHMENT_ID_THREAD_SEGMENT_MAX_CHARS)
        .collect();
    let segment = short.trim_end_matches(['-', '_']);
    if segment.is_empty() {
        return None;
    }
    if segment == PENDING_ATTACHMENT_THREAD_SEGMENT {
        Some(format!("_{PENDING_ATTACHMENT_THREAD_SEGMENT}"))
    } else {
        Some(segment.to_owned())
    }
}

fn attachment_id_extension_suffix(extension: Option<&str>) -> String {
    let Some(extension) = extension else {
        return String::new();
    };
    let normalized = extension
        .strip_prefix('.')
        .unwrap_or(extension)
        .to_lowercase();
    let valid = (1..=10).contains(&normalized.len())
        && normalized
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit());
    if valid {
        format!("-{normalized}")
    } else {
        "-bin".to_string()
    }
}

pub(crate) fn create_attachment_id(thread_id: &str, extension: Option<&str>) -> Option<String> {
    let thread_segment = to_safe_thread_attachment_segment(thread_id)?;
    Some(format!(
        "{thread_segment}-{}{}",
        Uuid::new_v4(),
        attachment_id_extension_suffix(extension)
    ))
}

fn normalize_posix_path(path: &str) -> String {
    let absolute = path.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for segment in path.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                if let Some(last) = parts.last()
                    && *last != ".."
                {
                    parts.pop();
                    continue;
                }
                if !absolute {
                    parts.push("..");
                }
            }
            other => parts.push(other),
        }
    }
    if absolute {
        format!("/{}", parts.join("/"))
    } else if parts.is_empty() {
        ".".to_string()
    } else {
        parts.join("/")
    }
}

fn normalize_attachment_relative_path(raw_relative_path: &str) -> Option<String> {
    let with_forward_slashes = raw_relative_path.replace('\\', "/");
    let normalized = normalize_posix_path(&with_forward_slashes);
    let stripped = normalized.trim_start_matches('/');
    if stripped.is_empty() || stripped.starts_with("..") || stripped.contains('\0') {
        return None;
    }
    Some(stripped.replace('\\', "/"))
}

fn normalize_components(path: &Path) -> PathBuf {
    let mut normalized = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized
}

fn resolve_node_path(input: &str) -> PathBuf {
    let path = Path::new(input);
    if path.is_absolute() {
        normalize_components(path)
    } else {
        let base = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        normalize_components(&base.join(path))
    }
}

fn resolve_attachment_relative_path(attachments_dir: &str, relative_path: &str) -> Option<String> {
    let normalized_relative_path = normalize_attachment_relative_path(relative_path)?;
    let attachments_root = resolve_node_path(attachments_dir);
    let file_path = normalize_components(&attachments_root.join(&normalized_relative_path));
    if file_path != attachments_root && file_path.starts_with(&attachments_root) {
        Some(file_path.to_string_lossy().into_owned())
    } else {
        None
    }
}

fn is_valid_domain(domain: &str) -> bool {
    if domain.encode_utf16().count() > MAX_DOMAIN_LENGTH {
        return false;
    }
    let lowered = domain.to_ascii_lowercase();
    let Some(rest) = ["https://", "http://", "wss://", "ws://"]
        .iter()
        .find_map(|scheme| lowered.strip_prefix(scheme))
    else {
        return false;
    };
    if rest.is_empty() {
        return false;
    }
    let (host, port) = match rest.rsplit_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (rest, None),
    };
    if let Some(port) = port
        && (port.is_empty() || port.len() > 5 || !port.bytes().all(|byte| byte.is_ascii_digit()))
    {
        return false;
    }
    let host = host.strip_prefix("*.").unwrap_or(host);
    if host.is_empty() {
        return false;
    }
    host.split('.').all(|label| {
        !label.is_empty()
            && label
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
    })
}

fn read_domains(value: Option<&Value>) -> Option<Value> {
    let values = value?.as_array()?;
    let domains: Vec<Value> = values
        .iter()
        .filter(|domain| domain.as_str().is_some_and(is_valid_domain))
        .take(MAX_DOMAINS)
        .cloned()
        .collect();
    if domains.is_empty() {
        None
    } else {
        Some(Value::Array(domains))
    }
}

fn read_mcp_app_csp(value: Option<&Value>) -> Option<Value> {
    let object = value?.as_object()?;
    let mut csp = Map::new();
    for key in [
        "connectDomains",
        "resourceDomains",
        "frameDomains",
        "baseUriDomains",
    ] {
        if let Some(domains) = read_domains(object.get(key)) {
            csp.insert(key.to_string(), domains);
        }
    }
    if csp.is_empty() {
        None
    } else {
        Some(Value::Object(csp))
    }
}

fn read_mcp_app_permissions(value: Option<&Value>) -> Option<Value> {
    let object = value?.as_object()?;
    let mut permissions = Map::new();
    for key in PERMISSION_KEYS {
        if object.get(key).is_some_and(Value::is_object) {
            permissions.insert(key.to_string(), Value::Object(Map::new()));
        }
    }
    if permissions.is_empty() {
        None
    } else {
        Some(Value::Object(permissions))
    }
}

fn string_list(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn mcp_app_content_security_policy(csp: Option<&Value>) -> String {
    let resources = csp
        .and_then(|csp| csp.get("resourceDomains"))
        .and_then(Value::as_array)
        .map(|domains| {
            domains
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default();
    let list = |domains: Option<&Value>, fallback: &str| -> String {
        let values = string_list(domains);
        if values.is_empty() {
            fallback.to_string()
        } else {
            values.join(" ")
        }
    };
    let frame_domains = string_list(csp.and_then(|csp| csp.get("frameDomains"))).join(" ");
    [
        "default-src 'none'".to_string(),
        format!("script-src 'unsafe-inline' {resources}")
            .trim()
            .to_string(),
        format!("style-src 'unsafe-inline' {resources}")
            .trim()
            .to_string(),
        format!("img-src data: blob: {resources}")
            .trim()
            .to_string(),
        format!("font-src data: {resources}").trim().to_string(),
        format!("media-src data: blob: {resources}")
            .trim()
            .to_string(),
        format!(
            "connect-src {}",
            list(csp.and_then(|csp| csp.get("connectDomains")), "'none'")
        ),
        format!("frame-src blob: {frame_domains}")
            .trim()
            .to_string(),
        "object-src 'none'".to_string(),
        format!(
            "base-uri {}",
            list(csp.and_then(|csp| csp.get("baseUriDomains")), "'none'")
        ),
        "form-action 'none'".to_string(),
    ]
    .join("; ")
}

fn escape_attribute(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len());
    for character in value.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '"' => escaped.push_str("&quot;"),
            '<' => escaped.push_str("&lt;"),
            other => escaped.push(other),
        }
    }
    escaped
}

fn doctype_prefix_length(html: &str) -> Option<usize> {
    let mut index = 0usize;
    if html.starts_with('\u{FEFF}') {
        index += '\u{FEFF}'.len_utf8();
    }
    while let Some(character) = html.get(index..).and_then(|rest| rest.chars().next()) {
        if !is_js_whitespace(character) {
            break;
        }
        index += character.len_utf8();
    }
    let rest = html.get(index..)?;
    if rest.len() < "<!doctype".len()
        || !rest
            .get(.."<!doctype".len())?
            .eq_ignore_ascii_case("<!doctype")
    {
        return None;
    }
    index += "<!doctype".len();
    let tail = html.get(index..)?;
    let close = tail.find('>')?;
    Some(index + close + 1)
}

fn inject_mcp_app_csp(html: &str, csp: Option<&Value>) -> String {
    let meta = format!(
        "<meta http-equiv=\"Content-Security-Policy\" content=\"{}\">",
        escape_attribute(&mcp_app_content_security_policy(csp))
    );
    match doctype_prefix_length(html) {
        Some(length) => format!(
            "{}{}{}",
            html.get(..length).unwrap_or(""),
            meta,
            html.get(length..).unwrap_or("")
        ),
        None => format!("<!doctype html>{meta}{html}"),
    }
}

/// `Buffer.from(input, "base64")`.
pub(crate) fn base64_decode(input: &str) -> Vec<u8> {
    let mut decoded = Vec::new();
    let mut buffer = 0u32;
    let mut bits = 0u32;
    for byte in input.bytes() {
        let value = match byte {
            b'A'..=b'Z' => Some(byte - b'A'),
            b'a'..=b'z' => Some(byte - b'a' + 26),
            b'0'..=b'9' => Some(byte - b'0' + 52),
            b'+' | b'-' => Some(62),
            b'/' | b'_' => Some(63),
            _ => None,
        };
        let Some(value) = value else {
            continue;
        };
        buffer = (buffer << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            decoded.push(((buffer >> bits) & 0xff) as u8);
        }
    }
    decoded
}

enum ReadHtml {
    Undefined,
    Null,
    Text(String),
}

fn read_mcp_app_document(contents: &[Value], uri: &str) -> Option<(Option<String>, Option<Value>)> {
    for content in contents {
        let Some(object) = content.as_object() else {
            continue;
        };
        if let Some(content_uri) = object.get("uri")
            && content_uri.as_str() != Some(uri)
        {
            continue;
        }
        let mime_type = object.get("mimeType").and_then(Value::as_str).unwrap_or("");
        let compact_mime_type: String = mime_type
            .chars()
            .filter(|character| !is_js_whitespace(*character))
            .collect();
        if compact_mime_type.to_lowercase() != MCP_APP_MIME_TYPE {
            continue;
        }
        let html = if let Some(text) = object.get("text").and_then(Value::as_str) {
            if text.encode_utf16().count() > MCP_APP_MAX_HTML_BYTES {
                ReadHtml::Null
            } else {
                ReadHtml::Text(text.to_string())
            }
        } else if let Some(blob) = object.get("blob").and_then(Value::as_str) {
            let max_blob_length = MCP_APP_MAX_HTML_BYTES.div_ceil(3) * 4;
            if blob.encode_utf16().count() > max_blob_length {
                ReadHtml::Null
            } else {
                ReadHtml::Text(String::from_utf8_lossy(&base64_decode(blob)).into_owned())
            }
        } else {
            ReadHtml::Undefined
        };
        match html {
            ReadHtml::Null => return Some((None, None)),
            ReadHtml::Undefined => continue,
            ReadHtml::Text(html) => {
                if js_trim(&html).is_empty() {
                    continue;
                }
                let meta = object
                    .get("_meta")
                    .and_then(Value::as_object)
                    .and_then(|meta| meta.get("ui"))
                    .cloned();
                return Some((Some(html), meta));
            }
        }
    }
    None
}

struct PendingDocumentWrite {
    file_path: String,
    write: Option<tokio::task::JoinHandle<std::io::Result<()>>>,
    finished: bool,
}

impl PendingDocumentWrite {
    fn start(file_path: &str, document: String) -> Self {
        let path = file_path.to_owned();
        let write = tokio::task::spawn_blocking(move || std::fs::write(&path, document));
        Self {
            file_path: file_path.to_owned(),
            write: Some(write),
            finished: false,
        }
    }

    async fn wait(mut self) -> std::io::Result<()> {
        let Some(handle) = self.write.as_mut() else {
            return Ok(());
        };
        let result = match (&mut *handle).await {
            Ok(result) => result,
            Err(error) => Err(std::io::Error::other(error)),
        };
        self.write = None;
        match result {
            Ok(()) => {
                self.finished = true;
                Ok(())
            }
            Err(error) => {
                let _ = tokio::fs::remove_file(&self.file_path).await;
                self.finished = true;
                Err(error)
            }
        }
    }
}

impl Drop for PendingDocumentWrite {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        let path = self.file_path.clone();
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        match self.write.take() {
            Some(handle) => {
                runtime.spawn(async move {
                    let _ = handle.await;
                    let _ = tokio::fs::remove_file(path).await;
                });
            }
            None => {
                runtime.spawn(async move {
                    let _ = tokio::fs::remove_file(path).await;
                });
            }
        }
    }
}

pub async fn snapshot_mcp_app(
    attachments_dir: &str,
    thread_id: &str,
    server: &str,
    tool: &str,
    resource_uri: &str,
    contents: &[Value],
) -> Result<Option<Value>, std::io::Error> {
    if !resource_uri.starts_with(MCP_APP_RESOURCE_SCHEME) {
        return Ok(None);
    }
    let Some((html, meta)) = read_mcp_app_document(contents, resource_uri) else {
        return Ok(None);
    };
    let Some(html) = html else {
        return Ok(None);
    };
    if encoder(&html).len() > MCP_APP_MAX_HTML_BYTES {
        return Ok(None);
    }
    let Some(attachment_id) = create_attachment_id(thread_id, Some("html")) else {
        return Ok(None);
    };
    let Some(file_path) =
        resolve_attachment_relative_path(attachments_dir, &format!("{attachment_id}.html"))
    else {
        return Ok(None);
    };
    let ui = meta
        .filter(Value::is_object)
        .unwrap_or_else(|| Value::Object(Map::new()));
    let csp = read_mcp_app_csp(ui.get("csp"));
    let document = inject_mcp_app_csp(&html, csp.as_ref());
    PendingDocumentWrite::start(&file_path, document)
        .wait()
        .await?;
    let permissions = read_mcp_app_permissions(ui.get("permissions"));
    let mut reference = Map::new();
    reference.insert("attachmentId".to_string(), Value::String(attachment_id));
    reference.insert("server".to_string(), Value::String(server.to_string()));
    reference.insert("tool".to_string(), Value::String(tool.to_string()));
    reference.insert(
        "resourceUri".to_string(),
        Value::String(resource_uri.to_string()),
    );
    if let Some(csp) = csp {
        reference.insert("csp".to_string(), csp);
    }
    if let Some(permissions) = permissions {
        reference.insert("permissions".to_string(), permissions);
    }
    if let Some(Value::Bool(prefers_border)) = ui.get("prefersBorder") {
        reference.insert("prefersBorder".to_string(), Value::Bool(*prefers_border));
    }
    Ok(Some(Value::Object(reference)))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use super::*;
    use serde_json::json;

    fn mcp_content(text: &str) -> Value {
        json!({
            "uri": "ui://server/app",
            "mimeType": MCP_APP_MIME_TYPE,
            "text": text,
            "_meta": {"ui": {"prefersBorder": false}}
        })
    }

    #[test]
    fn read_mcp_app_document_skips_other_items_and_returns_matching_text() {
        let contents = vec![
            json!("not an object"),
            json!({"uri": "ui://other/app", "mimeType": MCP_APP_MIME_TYPE, "text": "<p>x</p>"}),
            json!({"mimeType": "text/plain", "text": "<p>x</p>"}),
            json!({"uri": "ui://server/app", "mimeType": " TEXT/HTML ; PROFILE=mcp-app ", "text": "  "}),
            mcp_content("  <!doctype html>"),
        ];
        assert_eq!(
            read_mcp_app_document(&contents, "ui://server/app"),
            Some((
                Some("  <!doctype html>".to_string()),
                Some(json!({"prefersBorder": false}))
            ))
        );
    }

    #[test]
    fn read_mcp_app_document_bounds_text_and_blob_and_decodes_blob() {
        let oversized_text = "a".repeat(MCP_APP_MAX_HTML_BYTES + 1);
        assert_eq!(
            read_mcp_app_document(&[mcp_content(&oversized_text)], "ui://server/app"),
            Some((None, None))
        );
        let oversized_blob = "a".repeat(MCP_APP_MAX_HTML_BYTES.div_ceil(3) * 4 + 1);
        assert_eq!(
            read_mcp_app_document(
                &[json!({
                    "mimeType": MCP_APP_MIME_TYPE,
                    "blob": oversized_blob
                })],
                "ui://server/app"
            ),
            Some((None, None))
        );
        let decoded = read_mcp_app_document(
            &[json!({"mimeType": MCP_APP_MIME_TYPE, "blob": "aGVsbG8="})],
            "ui://server/app",
        );
        assert_eq!(decoded, Some((Some("hello".to_string()), None)));
    }

    #[tokio::test]
    async fn snapshot_mcp_app_returns_none_for_unmatched_or_oversized_documents() {
        let dir = tempfile::tempdir().unwrap();
        let contents = vec![mcp_content("<!doctype html>")];
        assert!(
            !snapshot_mcp_app(
                &dir.path().to_string_lossy(),
                "thread-1",
                "server",
                "tool",
                "https://not-ui",
                &contents
            )
            .await
            .unwrap()
            .is_some()
        );
        assert!(
            !snapshot_mcp_app(
                &dir.path().to_string_lossy(),
                "thread-1",
                "server",
                "tool",
                "ui://server/app",
                &[]
            )
            .await
            .unwrap()
            .is_some()
        );
        let oversized_text = "a".repeat(MCP_APP_MAX_HTML_BYTES + 1);
        assert!(
            !snapshot_mcp_app(
                &dir.path().to_string_lossy(),
                "thread-1",
                "server",
                "tool",
                "ui://server/app",
                &[mcp_content(&oversized_text)]
            )
            .await
            .unwrap()
            .is_some()
        );
        let multibyte = "😀".repeat(MCP_APP_MAX_HTML_BYTES / 4 + 1);
        assert!(
            !snapshot_mcp_app(
                &dir.path().to_string_lossy(),
                "thread-1",
                "server",
                "tool",
                "ui://server/app",
                &[mcp_content(&multibyte)]
            )
            .await
            .unwrap()
            .is_some()
        );
    }

    #[tokio::test]
    async fn snapshot_mcp_app_writes_document_and_returns_reference() {
        let dir = tempfile::tempdir().unwrap();
        let contents = vec![json!({
            "uri": "ui://server/app",
            "mimeType": MCP_APP_MIME_TYPE,
            "text": "<!doctype html><html></html>",
            "_meta": {"ui": {
                "csp": {
                    "connectDomains": ["https://example.com", "wss://*.example.com:8080", "http://bad domain"],
                    "resourceDomains": ["https://cdn.example.com"]
                },
                "permissions": {"camera": {}, "microphone": "no"},
                "prefersBorder": false
            }}
        })];
        let reference = snapshot_mcp_app(
            &dir.path().to_string_lossy(),
            "thread-1",
            "server",
            "tool",
            "ui://server/app",
            &contents,
        )
        .await
        .unwrap()
        .unwrap();
        let attachment_id = reference
            .get("attachmentId")
            .and_then(Value::as_str)
            .unwrap();
        assert!(attachment_id.starts_with("thread-1-"));
        assert!(attachment_id.ends_with("-html"));
        assert_eq!(reference.get("server"), Some(&json!("server")));
        assert_eq!(reference.get("tool"), Some(&json!("tool")));
        assert_eq!(
            reference.get("resourceUri"),
            Some(&json!("ui://server/app"))
        );
        assert_eq!(
            reference.get("csp"),
            Some(&json!({
                "connectDomains": ["https://example.com", "wss://*.example.com:8080"],
                "resourceDomains": ["https://cdn.example.com"]
            }))
        );
        assert_eq!(reference.get("permissions"), Some(&json!({"camera": {}})));
        assert_eq!(reference.get("prefersBorder"), Some(&json!(false)));
        let written =
            std::fs::read_to_string(dir.path().join(format!("{attachment_id}.html"))).unwrap();
        assert!(written.starts_with("<!doctype html><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; "));
        assert!(written.ends_with("</html>"));
    }

    #[tokio::test]
    async fn snapshot_mcp_app_omits_optional_reference_fields_without_meta() {
        let dir = tempfile::tempdir().unwrap();
        let reference = snapshot_mcp_app(
            &dir.path().to_string_lossy(),
            "thread-1",
            "server",
            "tool",
            "ui://server/app",
            &[json!({"mimeType": MCP_APP_MIME_TYPE, "text": "<p>x</p>"})],
        )
        .await
        .unwrap()
        .unwrap();
        assert!(reference.get("csp").is_none());
        assert!(reference.get("permissions").is_none());
        assert!(reference.get("prefersBorder").is_none());
        let attachment_id = reference
            .get("attachmentId")
            .and_then(Value::as_str)
            .unwrap();
        let written =
            std::fs::read_to_string(dir.path().join(format!("{attachment_id}.html"))).unwrap();
        assert!(written.starts_with("<!doctype html><meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; "));
    }

    #[tokio::test]
    async fn snapshot_mcp_app_rejects_invalid_thread_and_write_failure() {
        let dir = tempfile::tempdir().unwrap();
        let contents = vec![mcp_content("<p>x</p>")];
        assert!(
            !snapshot_mcp_app(
                &dir.path().to_string_lossy(),
                "!!!",
                "server",
                "tool",
                "ui://server/app",
                &contents
            )
            .await
            .unwrap()
            .is_some()
        );
        let not_a_dir = dir.path().join("not-a-dir");
        std::fs::write(&not_a_dir, "x").unwrap();
        let result = snapshot_mcp_app(
            &not_a_dir.to_string_lossy(),
            "thread-1",
            "server",
            "tool",
            "ui://server/app",
            &contents,
        )
        .await;
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn pending_document_write_removes_file_when_write_fails() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("partial.html");
        let write_path = path.clone();
        let write = tokio::spawn(async move {
            tokio::fs::write(&write_path, b"partial").await?;
            Err::<(), std::io::Error>(std::io::Error::other("simulated write failure"))
        });
        let guard = PendingDocumentWrite {
            file_path: path.to_string_lossy().into_owned(),
            write: Some(write),
            finished: false,
        };
        assert!(guard.wait().await.is_err());
        assert!(!path.exists());
    }

    #[tokio::test]
    async fn pending_document_write_cleans_up_after_drop_during_a_late_write() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("late.html");
        let write_path = path.clone();
        let write = tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            tokio::fs::write(&write_path, b"late write").await
        });
        let guard = PendingDocumentWrite {
            file_path: path.to_string_lossy().into_owned(),
            write: Some(write),
            finished: false,
        };
        drop(guard);
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        assert!(!path.exists());
    }

    #[test]
    fn attachment_path_helpers_normalize_and_reject_traversal() {
        assert_eq!(normalize_attachment_relative_path("../x"), None);
        assert_eq!(normalize_attachment_relative_path("a\0b"), None);
        assert_eq!(
            normalize_attachment_relative_path("a/../b"),
            Some("b".to_string())
        );
        assert_eq!(
            normalize_attachment_relative_path("a//b\\c"),
            Some("a/b/c".to_string())
        );
        let dir = tempfile::tempdir().unwrap();
        let resolved =
            resolve_attachment_relative_path(&dir.path().to_string_lossy(), "a/b").unwrap();
        assert!(Path::new(&resolved).ends_with("a/b"));
        assert_eq!(
            resolve_attachment_relative_path(&dir.path().to_string_lossy(), "../x"),
            None
        );
    }

    #[test]
    fn attachment_ids_sanitize_thread_segments() {
        let pending = create_attachment_id(" Pending ", Some(".html")).unwrap();
        assert!(pending.starts_with("_pending-"));
        assert!(pending.ends_with("-html"));
        assert_eq!(create_attachment_id("!!!", Some("html")), None);
        let invalid_extension = create_attachment_id("thread-1", Some("bad!extension")).unwrap();
        assert!(invalid_extension.ends_with("-bin"));
        let no_extension = create_attachment_id("thread-1", None).unwrap();
        assert!(!no_extension.ends_with("-bin"));
    }

    #[test]
    fn csp_and_permissions_filters_follow_the_mcp_app_schema() {
        assert_eq!(read_mcp_app_csp(None), None);
        assert_eq!(read_mcp_app_csp(Some(&json!({"connectDomains": []}))), None);
        let csp = read_mcp_app_csp(Some(&json!({
            "connectDomains": [
                "https://example.com",
                "http://localhost:8080",
                "ws://example.com",
                "wss://*.example.com",
                "ftp://example.com",
                "https://example.com/path",
                "https://example.com:123456"
            ],
            "frameDomains": "not-an-array"
        })))
        .unwrap();
        assert_eq!(
            csp,
            json!({"connectDomains": [
                "https://example.com",
                "http://localhost:8080",
                "ws://example.com",
                "wss://*.example.com"
            ]})
        );
        let many_domains: Vec<String> = (0..33)
            .map(|index| format!("https://d{index}.example.com"))
            .collect();
        let limited = read_mcp_app_csp(Some(&json!({"connectDomains": many_domains}))).unwrap();
        assert_eq!(
            limited
                .get("connectDomains")
                .and_then(Value::as_array)
                .map(|values| values.len()),
            Some(32)
        );
        assert_eq!(read_mcp_app_permissions(None), None);
        assert_eq!(
            read_mcp_app_permissions(Some(
                &json!({"camera": {}, "microphone": null, "geolocation": []})
            )),
            Some(json!({"camera": {}}))
        );
    }

    #[test]
    fn injects_csp_after_doctype_or_prepends_one() {
        let injected = inject_mcp_app_csp("\u{FEFF}  <!DOCTYPE html><html></html>", None);
        assert!(injected.starts_with(
            "\u{FEFF}  <!DOCTYPE html><meta http-equiv=\"Content-Security-Policy\" content="
        ));
        assert!(injected.ends_with("<html></html>"));
        let without_doctype = inject_mcp_app_csp("<html></html>", None);
        assert!(
            without_doctype.starts_with(
                "<!doctype html><meta http-equiv=\"Content-Security-Policy\" content="
            )
        );
        assert!(without_doctype.ends_with("<html></html>"));
        let policy = mcp_app_content_security_policy(None);
        assert!(policy.contains("connect-src 'none'"));
        assert!(policy.contains("base-uri 'none'"));
        assert!(policy.contains("default-src 'none'"));
    }
}
