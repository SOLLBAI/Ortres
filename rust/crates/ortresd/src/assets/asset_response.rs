//! `assetResponseHeaders` and `assetFileResponse` of `apps/server/src/http.ts`, and what
//! `HttpServerResponse.file` adds for a file it serves by path.

use std::io;

use axum::body::Bytes;
use futures::stream::BoxStream;
use ortres_provider::provider_failure::encode_uri_component;
use ortres_shared::js_text::js_trim;

use super::asset_access::read_mcp_app_html;
use super::asset_access::resolve_asset::{RenderIntent, ResolvedFile};
use super::html_injections::{
    FILE_PREVIEW_SCROLL_SCRIPT, inject_mcp_app_cookie_bootstrap, inject_mcp_app_document_bootstrap,
    inject_mcp_app_theme_bootstrap,
};
use super::media_file::{open_regular_file, stat_media_file};
use super::mime_types;

pub(super) const SVG_CONTENT_SECURITY_POLICY: &str =
    "default-src 'none'; style-src 'unsafe-inline'; sandbox";
// Opaque origin blocks cookies, storage and API access while allowing scripts.
const HTML_CONTENT_SECURITY_POLICY: &str =
    "sandbox allow-scripts allow-forms allow-popups allow-downloads";
const HTML_CONTENT_TYPE: &str = "text/html; charset=utf-8";

/// The body of an answer, before compression.
#[derive(Debug)]
pub enum AssetBody {
    /// Node's empty response: never compressed, and no `Vary`.
    Empty,
    Bytes(Vec<u8>),
    /// `length` bytes of `file` from `offset`.
    File {
        file: tokio::fs::File,
        offset: u64,
        length: u64,
    },
    /// Its length, when known, is in `content-length`.
    Stream(Chunks),
}

pub struct Chunks(pub BoxStream<'static, io::Result<Bytes>>);

impl std::fmt::Debug for Chunks {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("Chunks")
    }
}

#[derive(Debug)]
pub struct AssetResponse {
    pub status: u16,
    /// Lower-case names, each once.
    pub headers: Vec<(&'static str, String)>,
    pub body: AssetBody,
}

impl AssetResponse {
    pub fn header(&self, name: &str) -> Option<&str> {
        let found = self.headers.iter().find(|(header, _)| *header == name);
        found.map(|(_, value)| value.as_str())
    }

    pub fn set(&mut self, name: &'static str, value: impl Into<String>) {
        self.remove(name);
        self.headers.push((name, value.into()));
    }

    pub fn remove(&mut self, name: &str) {
        self.headers.retain(|(header, _)| *header != name);
    }

    /// `HttpServerResponse.text`.
    pub fn text(status: u16, text: &str) -> Self {
        Self {
            status,
            headers: vec![
                ("content-type", "text/plain".to_owned()),
                ("content-length", text.len().to_string()),
            ],
            body: AssetBody::Bytes(text.as_bytes().to_vec()),
        }
    }

    fn internal_server_error() -> Self {
        Self::text(500, "Internal Server Error")
    }
}

/// `asset.kind === "bytes"` in `layerAssetRoute`.
pub fn bytes_response(bytes: Vec<u8>, mime_type: String) -> AssetResponse {
    AssetResponse {
        status: 200,
        headers: vec![
            ("cache-control", "private, max-age=3600".to_owned()),
            ("x-content-type-options", "nosniff".to_owned()),
            ("content-type", mime_type),
            ("content-length", bytes.len().to_string()),
        ],
        body: AssetBody::Bytes(bytes),
    }
}

/// `[\w!#$&^.+-]+`.
pub(super) fn is_mime_token(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_!#$&^.+-".contains(&byte))
}

fn is_mime_type_shaped(text: &str) -> bool {
    text.split_once('/')
        .is_some_and(|(kind, subtype)| is_mime_token(kind) && is_mime_token(subtype))
}

/// `/(?:\/xml(?:$|-)|\+xml$)/`.
fn is_xml_type(mime_type: &str) -> bool {
    mime_type.ends_with("/xml") || mime_type.contains("/xml-") || mime_type.ends_with("+xml")
}

fn is_media_type(mime_type: &str) -> bool {
    let lower = mime_type.to_ascii_lowercase();
    lower.starts_with("audio/") || lower.starts_with("video/")
}

fn is_safe_download_mime_type(mime_type: &str) -> bool {
    let lower = js_trim(mime_type).to_lowercase();
    is_mime_type_shaped(mime_type) && lower != "text/html" && !is_xml_type(&lower)
}

/// `downloadContentDisposition`.
pub fn download_content_disposition(file_name: Option<&str>) -> String {
    let Some(file_name) = file_name else {
        return "attachment".to_owned();
    };
    let sanitized: String = file_name
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '"' | '\\') {
                '_'
            } else {
                c
            }
        })
        .collect();
    // Without the `u` flag, JavaScript replaces each UTF-16 unit.
    let ascii_fallback: String = sanitized
        .chars()
        .flat_map(|c| match c {
            ' '..='~' => std::iter::repeat_n(c, 1),
            _ => std::iter::repeat_n('_', c.len_utf16()),
        })
        .collect();
    if ascii_fallback == sanitized {
        return format!("attachment; filename=\"{ascii_fallback}\"");
    }
    let extended = encode_uri_component(&sanitized)
        .replace('\'', "%27")
        .replace('(', "%28")
        .replace(')', "%29")
        .replace('*', "%2A");
    format!("attachment; filename=\"{ascii_fallback}\"; filename*=UTF-8''{extended}")
}

/// `assetResponseHeaders`.
pub fn asset_response_headers(
    file_path: &str,
    download: bool,
    file_name: Option<&str>,
    mime_type: Option<&str>,
) -> Vec<(&'static str, String)> {
    let lower_path = file_path.to_lowercase();
    let inline = mime_type.map(|mime| js_trim(mime.split(';').next().unwrap_or(mime)));
    let mut headers = vec![
        ("cache-control", "private, max-age=3600".to_owned()),
        ("x-content-type-options", "nosniff".to_owned()),
    ];
    let mut set = |name: &'static str, value: &str| headers.push((name, value.to_owned()));
    let mut policy = None;
    if download {
        set(
            "content-disposition",
            &download_content_disposition(file_name),
        );
        policy = Some("default-src 'none'; sandbox");
        let content_type = mime_type.filter(|mime| is_safe_download_mime_type(mime));
        set(
            "content-type",
            content_type.unwrap_or("application/octet-stream"),
        );
    } else if let Some(inline) =
        inline.filter(|mime| is_mime_type_shaped(mime) && is_media_type(mime))
    {
        set("content-type", inline);
    } else if let Some(inline) = inline
        .map(str::to_lowercase)
        .filter(|mime| matches!(mime.as_str(), "application/pdf" | "text/html"))
    {
        if inline == "text/html" {
            set("content-type", HTML_CONTENT_TYPE);
            policy = Some(HTML_CONTENT_SECURITY_POLICY);
        } else {
            set("content-type", "application/pdf");
        }
    } else if lower_path.ends_with(".html") || lower_path.ends_with(".htm") {
        set("content-type", HTML_CONTENT_TYPE);
        policy = Some(HTML_CONTENT_SECURITY_POLICY);
    }
    if !download && mime_types::get_type(&lower_path).is_some_and(is_xml_type) {
        policy = Some(SVG_CONTENT_SECURITY_POLICY);
    }
    if let Some(policy) = policy {
        headers.push(("content-security-policy", policy.to_owned()));
    }
    headers
}

#[derive(Debug, PartialEq, Eq)]
enum ByteRange {
    Unsatisfiable,
    Range { start: u64, end: u64 },
}

/// `assetByteRange`; `None` answers the whole file.
fn asset_byte_range(header: &str, size: u64) -> Option<ByteRange> {
    let header = js_trim(header);
    let unit = header.get(..6)?;
    if !unit.eq_ignore_ascii_case("bytes=") {
        return None;
    }
    let (first, last) = header.get(6..)?.split_once('-')?;
    let digits = |text: &str| text.bytes().all(|byte| byte.is_ascii_digit());
    if !digits(first) || !digits(last) || (first.is_empty() && last.is_empty()) {
        return None;
    }
    // A number past `u128` is past every file, so it may stand at the top.
    let number = |text: &str| (!text.is_empty()).then(|| text.parse().unwrap_or(u128::MAX));
    // Compared as text: two numbers past `u128` still have an order.
    let order = |text: &str| {
        let text = text.trim_start_matches('0').to_owned();
        (text.len(), text)
    };
    if !first.is_empty() && !last.is_empty() && order(last) < order(first) {
        return None;
    }
    let (first, last) = (number(first), number(last));
    let size = u128::from(size);
    if size == 0 || first.is_some_and(|first| first >= size) || (first.is_none() && last == Some(0))
    {
        return Some(ByteRange::Unsatisfiable);
    }
    let start = first.unwrap_or_else(|| match last {
        Some(last) if last < size => size - last,
        _ => 0,
    });
    let end = match (first, last) {
        (Some(_), Some(last)) if last < size => last,
        _ => size - 1,
    };
    Some(ByteRange::Range {
        start: u64::try_from(start).ok()?,
        end: u64::try_from(end).ok()?,
    })
}

/// `Date.prototype.toUTCString` of a time in milliseconds.
pub fn utc_string(milliseconds: i64) -> Option<String> {
    let time = jiff::Timestamp::from_millisecond(milliseconds).ok()?;
    Some(time.strftime("%a, %d %b %Y %H:%M:%S GMT").to_string())
}

/// The whole document, with what the client adds to show it.
fn document(head: bool, mut response: AssetResponse, body: Vec<u8>) -> AssetResponse {
    response.set("content-length", body.len().to_string());
    response.body = if head {
        AssetBody::Empty
    } else {
        AssetBody::Bytes(body)
    };
    response
}

/// What `fileSystem.stat` says of a file served by its path.
struct PathInfo {
    size: u64,
    /// `info.mtime.getTime()`: Effect stats with `bigint`, which truncates to the millisecond.
    mtime_ms: i64,
}

async fn open_path(file_path: &str) -> io::Result<(tokio::fs::File, PathInfo)> {
    let path = file_path.to_owned();
    let file = tokio::task::spawn_blocking(move || open_regular_file(&path))
        .await
        .map_err(io::Error::other)??;
    let file = tokio::fs::File::from_std(file);
    let metadata = file.metadata().await?;
    let since_epoch = metadata
        .modified()?
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let mtime_ms = i64::try_from(since_epoch.as_millis()).map_err(io::Error::other)?;
    Ok((
        file,
        PathInfo {
            size: metadata.len(),
            mtime_ms,
        },
    ))
}

/// `false` for a time that has no text.
fn set_validators(response: &mut AssetResponse, info: &PathInfo) -> bool {
    let Some(modified) = utc_string(info.mtime_ms) else {
        return false;
    };
    response.set("etag", format!("\"{:x}-{:x}\"", info.size, info.mtime_ms));
    response.set("last-modified", modified);
    true
}

/// `HttpServerResponse.file` of a whole file. `None` when it cannot be read.
pub async fn file_response(
    path: &str,
    headers: Vec<(&'static str, String)>,
) -> Option<AssetResponse> {
    let (file, info) = open_path(path).await.ok()?;
    let mut response = AssetResponse {
        status: 200,
        headers,
        body: AssetBody::Empty,
    };
    response.set("content-length", info.size.to_string());
    if !set_validators(&mut response, &info) {
        return None;
    }
    response.body = AssetBody::File {
        file,
        offset: 0,
        length: info.size,
    };
    Some(response)
}

/// `assetFileResponse`. A request answers `GET` unless `head`; `range` and `if_range` are the
/// request's headers.
pub async fn asset_file_response(
    asset: ResolvedFile,
    head: bool,
    range: Option<&str>,
    if_range: Option<&str>,
) -> AssetResponse {
    let ResolvedFile {
        path,
        download,
        file_name,
        mime_type,
        file,
        render_intent,
    } = asset;
    let mut response = AssetResponse {
        status: 200,
        headers: asset_response_headers(
            &path,
            download,
            file_name.as_deref(),
            mime_type.as_deref(),
        ),
        body: AssetBody::Empty,
    };
    let is_document = !download && response.header("content-type") == Some(HTML_CONTENT_TYPE);
    if render_intent == Some(RenderIntent::McpApp) && is_document {
        return match read_mcp_app_html(&path).await {
            Err(_) => AssetResponse::internal_server_error(),
            Ok(None) => AssetResponse::text(413, "MCP app is too large to preview."),
            Ok(Some(bytes)) => {
                // `TextDecoder` drops a leading byte order mark.
                let text = String::from_utf8_lossy(&bytes);
                let text = text.strip_prefix('\u{FEFF}').unwrap_or(&text);
                let html = inject_mcp_app_document_bootstrap(&inject_mcp_app_cookie_bootstrap(
                    &inject_mcp_app_theme_bootstrap(text),
                ));
                document(head, response, html.into_bytes())
            }
        };
    }
    if render_intent == Some(RenderIntent::FilePreview) && is_document {
        match read_mcp_app_html(&path).await {
            Err(_) => return AssetResponse::internal_server_error(),
            // A page too large to buffer is served as is, without scroll restoration.
            Ok(None) => {}
            Ok(Some(mut bytes)) => {
                bytes.extend_from_slice(FILE_PREVIEW_SCROLL_SCRIPT.as_bytes());
                return document(head, response, bytes);
            }
        }
    }
    let media = match &file {
        Some(file) => match stat_media_file(&path, file).await {
            Ok(info) => Some(info),
            Err(_) => return AssetResponse::internal_server_error(),
        },
        None => None,
    };
    let is_media = response.header("content-type").is_some_and(is_media_type);
    if is_media {
        // Without file identity, validators cannot guarantee byte equality; attachments must also
        // expire with their URL.
        response.set("cache-control", "private, no-store");
    }
    response.set("accept-ranges", "bytes");
    // Node has the file's size before it opens it; here the open one says it.
    let by_path = match &media {
        Some(_) => None,
        None => open_path(&path).await.ok(),
    };
    let size = match (&media, &by_path) {
        (Some(info), _) => info.size,
        (None, Some((_, info))) => info.size,
        (None, None) => return AssetResponse::internal_server_error(),
    };
    let mut offset = 0;
    let mut bytes_to_read = None;
    // If-Range requires a matching validator. A full response is safe when we cannot validate it.
    if let Some(range) = range.filter(|range| !head && !range.is_empty() && if_range.is_none()) {
        match asset_byte_range(range, size) {
            Some(ByteRange::Unsatisfiable) => {
                response.status = 416;
                response.set("content-range", format!("bytes */{size}"));
                return response;
            }
            Some(ByteRange::Range { start, end }) => {
                response.status = 206;
                offset = start;
                bytes_to_read = Some(end - start + 1);
                response.set("content-range", format!("bytes {start}-{end}/{size}"));
            }
            None => {}
        }
    }
    let length = bytes_to_read.unwrap_or(size);
    if response.header("content-type").is_none() {
        let content_type = mime_types::get_type(&path).unwrap_or("application/octet-stream");
        response.set("content-type", content_type);
    }
    response.set("content-length", length.to_string());
    if let (Some(file), Some(info)) = (file, media) {
        if !is_media {
            let Ok(mtime_ms) = i64::try_from(info.mtime_ns / 1_000_000) else {
                return AssetResponse::internal_server_error();
            };
            let Some(modified) = utc_string(mtime_ms) else {
                return AssetResponse::internal_server_error();
            };
            response.set("last-modified", modified);
            response.set("etag", format!("W/\"{:x}-{mtime_ms:x}\"", info.size));
        }
        if !head && length > 0 {
            response.body = AssetBody::File {
                file: file.file,
                offset,
                length,
            };
        }
        return response;
    }
    let Some((file, info)) = by_path else {
        return AssetResponse::internal_server_error();
    };
    if !set_validators(&mut response, &info) {
        return AssetResponse::internal_server_error();
    }
    // A file served by its path keeps its body for a `HEAD`, which Node compresses by.
    response.body = AssetBody::File {
        file,
        offset,
        length,
    };
    response
}

#[cfg(test)]
#[path = "asset_response_tests.rs"]
mod tests;
