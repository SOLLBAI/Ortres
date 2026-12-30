//! The web app's files as `handleStaticAndDevRequest` of `apps/server/src/http.ts` serves them,
//! without its development server, and what else Node's port answers while there is no Node.

use std::collections::{BTreeMap, HashSet};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, Method, Response};
use ortres_fs::metadata::namespaced_path;
use ortres_shared::date_parse::date_parse;
use ortres_shared::js_text::js_trim;
use serde::Deserialize;
use serde_json::json;

use crate::assets::asset_response::{AssetBody, AssetResponse, utc_string};
use crate::assets::asset_route::{request_header, send};
use crate::assets::media_file::open_regular_file;
use crate::assets::mime_types;
use crate::http_cors::{
    BROWSER_API_CORS_ALLOWED_HEADERS, BROWSER_API_CORS_ALLOWED_METHODS, MCP_HTTP_PATH,
};
use crate::request_url::request_url;

const INDEX: &str = "index.html";
/// `SERVER_ROUTE_PREFIXES` of devProxy.ts, and the inference routes.
const SERVER_PATHS: [&str; 6] = [
    "/api",
    "/oauth",
    "/.well-known",
    "/ws",
    MCP_HTTP_PATH,
    "/inference",
];

/// An entry of Vite's `manifest.json`.
#[derive(Deserialize)]
struct BuiltEntry {
    file: String,
    #[serde(default)]
    css: Vec<String>,
    #[serde(default)]
    assets: Vec<String>,
}

pub struct WebApp {
    /// Absolute. `None` where no web app is installed.
    root: Option<PathBuf>,
    /// The files whose name changes with their content.
    built: HashSet<String>,
}

struct Opened {
    file: std::fs::File,
    size: u64,
    modified_ms: Option<i64>,
}

enum Located {
    Refused,
    /// The path's parts below the root.
    File(Vec<String>),
}

impl WebApp {
    pub fn open(root: Option<PathBuf>) -> Self {
        let built = root.as_deref().and_then(read_manifest).unwrap_or_default();
        Self { root, built }
    }

    /// `target` is the request's path as it was sent, with or without its query.
    async fn respond(&self, method: &Method, target: &str, headers: &HeaderMap) -> Response<Body> {
        let head = *method == Method::HEAD;
        let response = if *method == Method::OPTIONS {
            preflight()
        } else if (!head && *method != Method::GET) || !decodes(target) {
            empty(404)
        } else {
            self.file(target, headers)
                .await
                .unwrap_or_else(|_| AssetResponse::text(500, "Internal Server Error"))
        };
        let accept_encoding = request_header(headers, "accept-encoding");
        send(response, head, accept_encoding.as_deref())
    }

    async fn file(&self, target: &str, headers: &HeaderMap) -> io::Result<AssetResponse> {
        let host = request_header(headers, "host");
        let request = json!({ "url": target, "headers": { "host": host } });
        let Some(url) = request_url(&request) else {
            return Ok(AssetResponse::text(400, "Bad Request"));
        };
        let Some(root) = &self.root else {
            return Ok(AssetResponse::text(
                503,
                "No static directory configured and no dev URL set.",
            ));
        };
        let Located::File(mut parts) = locate(url.path()) else {
            return Ok(AssetResponse::text(400, "Invalid static file path"));
        };
        let mut opened = open(root, &parts).await?;
        if opened.is_none() {
            parts = vec![INDEX.to_owned()];
            opened = open(root, &parts).await?;
        }
        Ok(match opened {
            Some(opened) => self.opened(&parts.join("/"), opened, headers),
            None => AssetResponse::text(404, "Not Found"),
        })
    }

    fn opened(&self, relative: &str, opened: Opened, headers: &HeaderMap) -> AssetResponse {
        let mime_type = mime_types::get_type(relative).unwrap_or("application/octet-stream");
        let is_html = mime_type == "text/html";
        // A hash-like name is not enough: custom static files can use the same naming pattern.
        let immutable = !is_html && has_build_hash(relative) && self.built.contains(relative);
        let mut response = empty(200);
        response.set(
            "cache-control",
            if immutable {
                "public, max-age=31536000, immutable"
            } else {
                "no-cache"
            },
        );
        if is_html {
            // The app can approve agents and start threads in one click, so no other site may
            // frame it. It gets no validators either: deployments can preserve HTML size and mtime
            // while changing its bundle URLs.
            response.set("content-security-policy", "frame-ancestors 'none'");
            response.set("x-frame-options", "DENY");
        } else if let Some(modified_ms) = opened.modified_ms
            && let Some(modified) = utc_string(modified_ms)
        {
            response.set("etag", format!("W/\"{:x}-{modified_ms:x}\"", opened.size));
            response.set("last-modified", modified);
        }
        if !is_html && unchanged(&response, headers) {
            response.status = 304;
            response.set("vary", "Accept-Encoding");
            return response;
        }
        response.set(
            "content-type",
            if is_html {
                "text/html; charset=utf-8"
            } else {
                mime_type
            },
        );
        response.set("content-length", opened.size.to_string());
        response.body = AssetBody::File {
            file: tokio::fs::File::from_std(opened.file),
            offset: 0,
            length: opened.size,
        };
        response
    }
}

/// Everything ortresd hands on, answered in Node's place.
pub async fn answer(State(app): State<Arc<WebApp>>, request: Request) -> Response<Body> {
    let (parts, _) = request.into_parts();
    let path = parts.uri.path();
    let is_preflight = parts.method == Method::OPTIONS && path != MCP_HTTP_PATH;
    if !is_preflight && is_server_path(path) {
        let response = AssetResponse::text(503, "This server runs without this route.");
        return send(response, parts.method == Method::HEAD, None);
    }
    app.respond(&parts.method, path, &parts.headers).await
}

fn is_server_path(path: &str) -> bool {
    SERVER_PATHS.iter().any(|prefix| {
        path.strip_prefix(prefix)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    })
}

fn empty(status: u16) -> AssetResponse {
    AssetResponse {
        status,
        headers: Vec::new(),
        body: AssetBody::Empty,
    }
}

/// `HttpMiddleware.cors` for any origin; `send` names the origin.
fn preflight() -> AssetResponse {
    let mut response = empty(204);
    response.set(
        "access-control-allow-methods",
        BROWSER_API_CORS_ALLOWED_METHODS.join(", "),
    );
    response.set("access-control-max-age", "600");
    response.set(
        "access-control-allow-headers",
        BROWSER_API_CORS_ALLOWED_HEADERS.join(","),
    );
    response
}

/// Whether `decodeURIComponent` takes the path, without which Node's router finds no route.
fn decodes(target: &str) -> bool {
    let path = target.split(['?', '#']).next().unwrap_or(target);
    let mut decoded = Vec::with_capacity(path.len());
    let mut bytes = path.bytes();
    let digit = |byte: Option<u8>| byte.and_then(|byte| char::from(byte).to_digit(16));
    while let Some(byte) = bytes.next() {
        if byte != b'%' {
            decoded.push(byte);
            continue;
        }
        let (Some(high), Some(low)) = (digit(bytes.next()), digit(bytes.next())) else {
            return false;
        };
        decoded.push((high * 16 + low) as u8);
    }
    std::str::from_utf8(&decoded).is_ok()
}

/// `path` is a parsed URL's, so it has no `.` or `..` segment and no backslash. It stays encoded,
/// as Node looks it up.
fn locate(path: &str) -> Located {
    let mut parts: Vec<String> = path
        .split('/')
        .filter(|part| !part.is_empty())
        .map(str::to_owned)
        .collect();
    // On Windows a colon names a drive or another stream of a file.
    let has_drive = cfg!(windows) && parts.first().is_some_and(|first| first.contains(':'));
    if has_drive || parts.first().is_some_and(|first| first.starts_with("..")) {
        return Located::Refused;
    }
    let has_extension = parts
        .last()
        .is_some_and(|name| name.rfind('.').is_some_and(|dot| dot > 0));
    if !has_extension {
        parts.push(INDEX.to_owned());
    }
    Located::File(parts)
}

/// `None` where no regular file is.
async fn open(root: &Path, parts: &[String]) -> io::Result<Option<Opened>> {
    if cfg!(windows) && parts.iter().any(|part| part.contains(':')) {
        return Ok(None);
    }
    let mut path = root.to_path_buf();
    path.extend(parts);
    tokio::task::spawn_blocking(move || open_blocking(&path))
        .await
        .map_err(io::Error::other)?
}

fn open_blocking(path: &Path) -> io::Result<Option<Opened>> {
    let Some(path) = path.to_str() else {
        return Ok(None);
    };
    if !std::fs::metadata(namespaced_path(path)).is_ok_and(|info| info.is_file()) {
        return Ok(None);
    }
    let file = match open_regular_file(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let info = file.metadata()?;
    Ok(Some(Opened {
        size: info.len(),
        modified_ms: info.modified().ok().and_then(milliseconds),
        file,
    }))
}

fn milliseconds(time: SystemTime) -> Option<i64> {
    let since_epoch = time.duration_since(UNIX_EPOCH).ok()?;
    i64::try_from(since_epoch.as_millis()).ok()
}

/// `None` for a manifest that is missing or not one, as Node then marks no file immutable.
fn read_manifest(root: &Path) -> Option<HashSet<String>> {
    let text = std::fs::read(root.join(".vite").join("manifest.json")).ok()?;
    let entries: BTreeMap<String, BuiltEntry> = serde_json::from_slice(&text).ok()?;
    let files = entries.into_values().flat_map(|entry| {
        std::iter::once(entry.file)
            .chain(entry.css)
            .chain(entry.assets)
    });
    Some(files.collect())
}

/// `/^assets\/.+-[\w-]{8}\.[^/]+$/`.
fn has_build_hash(relative: &str) -> bool {
    let Some(rest) = relative.strip_prefix("assets/") else {
        return false;
    };
    rest.match_indices('.').any(|(dot, _)| {
        let (before, after) = (&rest.as_bytes()[..dot], &rest[dot + 1..]);
        let Some((name, hash)) = before.split_last_chunk::<8>() else {
            return false;
        };
        let in_hash = |byte: &u8| byte.is_ascii_alphanumeric() || b"_-".contains(byte);
        name.len() > 1
            && name.ends_with(b"-")
            && hash.iter().all(in_hash)
            && !after.is_empty()
            && !after.contains('/')
    })
}

/// If-None-Match precedes dates and uses weak comparison even across compression.
fn unchanged(response: &AssetResponse, headers: &HeaderMap) -> bool {
    if let Some(candidates) = request_header(headers, "if-none-match") {
        let etag = response.header("etag").and_then(|etag| etag.get(2..));
        return candidates.split(',').map(js_trim).any(|candidate| {
            let strong = candidate
                .strip_prefix("W/")
                .or_else(|| candidate.strip_prefix("w/"));
            candidate == "*" || etag.is_some_and(|etag| strong.unwrap_or(candidate) == etag)
        });
    }
    let since = request_header(headers, "if-modified-since").and_then(|date| date_parse(&date));
    let modified = response.header("last-modified").and_then(date_parse);
    matches!((modified, since), (Some(modified), Some(since)) if modified <= since)
}

#[cfg(test)]
#[path = "web_app_tests.rs"]
mod tests;
