//! `/api/m3-plugins`: `m3PluginRoute.ts` of `apps/server/src`, which says who may ask for what, and
//! `m3/plugin-host/server/httpHandler.ts`, which answers.

use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::http::{Method, StatusCode};
use ortres_shared::js_text::js_trim;
use reqwest::Url;
use serde_json::{Map, Value, json};

use super::live::access;
use super::{Answer, MAX_BODY_BYTES, READ, Refusal, Request, decoded, failed};
use crate::assets::asset_response::{AssetBody, AssetResponse};
use crate::assets::asset_route::request_header;
use crate::auth::owner::Answering;
use crate::plugins::{Plugin, PluginHost, SDK, bridge_event};
use crate::proxy::status;

const PREFIX: &str = "/api/m3-plugins";
const STATIC: &str = "/api/m3-plugins/static/";
const SIDECAR: &str = "/api/m3-plugins/sidecar/";
const CONTENT_SECURITY_POLICY: &str = "sandbox allow-scripts allow-forms";
const TERMINAL: &str = "terminal:operate";
/// These run code on this machine: they install plugins, start programs or write files of plugins.
const RUNS_CODE: [&str; 5] = [
    "/api/m3-plugins/install",
    "/api/m3-plugins/uninstall",
    "/api/m3-plugins/toggle",
    "/api/m3-plugins/reload",
    "/api/m3-plugins/event",
];
const SIDECAR_LIMIT: Duration = Duration::from_secs(15);
/// Of what is sent on to the program of a plugin.
const MAX_SIDECAR_BODY_BYTES: usize = 100 * 1024 * 1024;

pub(super) fn serves(method: &Method, path: &str) -> bool {
    let is_read = *method == Method::GET || *method == Method::HEAD;
    match path.strip_prefix(PREFIX) {
        Some("") => is_read,
        Some(rest) => rest.starts_with('/') && *method != Method::OPTIONS,
        None => false,
    }
}

/// The page of a plugin has an origin of its own, so what it loads comes without a session. Only
/// files of an installed plugin are served to it.
fn is_public(path: &str) -> bool {
    path == "/api/m3-plugins/sdk.js" || path.starts_with(STATIC)
}

fn scope_of(path: &str) -> &'static str {
    if RUNS_CODE.contains(&path) {
        TERMINAL
    } else {
        READ
    }
}

fn answer_of(status: u16, content_type: String, body: Vec<u8>) -> AssetResponse {
    let mut headers = vec![
        ("content-type", content_type),
        ("cache-control", "no-store".to_owned()),
    ];
    // An answer with one of these has no body, so it states no length either.
    let body = if matches!(status, 204 | 304) {
        AssetBody::Empty
    } else {
        headers.push(("content-length", body.len().to_string()));
        AssetBody::Bytes(body)
    };
    AssetResponse {
        status,
        headers,
        body,
    }
}

fn json_of(status: u16, body: &Value) -> AssetResponse {
    let kind = "application/json; charset=utf-8".to_owned();
    answer_of(status, kind, body.to_string().into_bytes())
}

fn error_of(status: u16, message: &str) -> AssetResponse {
    json_of(status, &json!({ "ok": false, "error": message }))
}

fn sandboxed(mut answer: AssetResponse) -> AssetResponse {
    answer.set("content-security-policy", CONTENT_SECURITY_POLICY);
    answer
}

async fn read_body(body: Body, limit: usize) -> Result<Vec<u8>, Refusal> {
    let body = to_bytes(body, limit).await;
    let body = body.map_err(|_| Box::new(status(StatusCode::PAYLOAD_TOO_LARGE)))?;
    Ok(body.to_vec())
}

/// What is not a JSON object reads as an empty one.
async fn read_object(body: Body) -> Result<Map<String, Value>, Refusal> {
    let body = read_body(body, MAX_BODY_BYTES).await?;
    Ok(serde_json::from_slice(&body).unwrap_or_default())
}

fn text_of(body: &Map<String, Value>, name: &str) -> Option<String> {
    let text = js_trim(body.get(name)?.as_str()?);
    (!text.is_empty()).then(|| text.to_owned())
}

/// The id of a plugin and what follows it, still encoded; `None` where `decodeURIComponent` throws.
fn split(rest: &str) -> Option<(String, Option<&str>)> {
    let (id, path) = match rest.split_once('/') {
        Some((id, path)) => (id, Some(path)),
        None => (rest, None),
    };
    Some((decoded(id)?, path))
}

/// `host` is `None` until this server has the plugins.
pub(super) async fn answer(
    sign_in: &Answering,
    host: Option<Arc<PluginHost>>,
    request: &Request,
    body: Body,
) -> Answer {
    // The same path decides who may ask and what is answered.
    let path = request.url.path();
    if !is_public(path) {
        access::admit(sign_in, &request.read, scope_of(path)).await?;
    }
    let host = host.ok_or_else(failed)?;
    let method = &request.parts.method;
    if let Some(rest) = path.strip_prefix(SIDECAR) {
        let (id, path) = split(rest).ok_or_else(failed)?;
        let answer = ask_sidecar(&host, &id, path.unwrap_or_default(), request, body).await?;
        return Ok(sandboxed(answer));
    }
    if *method == Method::POST && RUNS_CODE.contains(&path) {
        let (path, body) = (path.to_owned(), read_object(body).await?);
        // A client that leaves does not stop a change half way.
        let changed = tokio::spawn(async move { change(&host, &path, body).await });
        return changed.await.map_err(|_| failed())?;
    }
    if *method == Method::GET {
        if path == PREFIX {
            let plugins = serde_json::to_value(host.list().await).map_err(|_| failed())?;
            return Ok(json_of(200, &plugins));
        }
        if path == "/api/m3-plugins/sdk.js" {
            let kind = "application/javascript; charset=utf-8".to_owned();
            return Ok(answer_of(200, kind, SDK.as_bytes().to_vec()));
        }
        if let Some(rest) = path.strip_prefix(STATIC) {
            let (id, path) = split(rest).ok_or_else(failed)?;
            let asset = host.asset(&id, path.unwrap_or("index.html")).await;
            return Ok(match asset {
                Some(asset) => {
                    let kind = asset.content_type.to_owned();
                    sandboxed(answer_of(200, kind, asset.bytes))
                }
                None => error_of(404, "Plugin asset not found."),
            });
        }
    }
    Ok(error_of(404, "Unknown M3 plugin endpoint."))
}

/// `path` is one of [`RUNS_CODE`].
async fn change(host: &PluginHost, path: &str, body: Map<String, Value>) -> Answer {
    let done = |plugin: Result<Plugin, (u16, String)>| match plugin {
        Ok(plugin) => json_of(200, &json!({ "ok": true, "plugin": plugin })),
        Err((status, error)) => error_of(status, &error),
    };
    let id = text_of(&body, "pluginId");
    Ok(match path {
        "/api/m3-plugins/install" => {
            let Some(source) = text_of(&body, "source") else {
                return Ok(error_of(400, "Missing required field \"source\"."));
            };
            let link = body.get("link") == Some(&Value::Bool(true));
            let id = text_of(&body, "id");
            let installed = host.install(source, id.as_deref(), link).await;
            done(installed.map_err(|error| (400, error)))
        }
        "/api/m3-plugins/uninstall" => {
            let Some(id) = id else {
                return Ok(error_of(400, "Missing required field \"pluginId\"."));
            };
            let removed = host.uninstall(&id).await.map_err(|error| {
                tracing::error!(error, "a plugin could not be removed");
                failed()
            })?;
            json_of(
                200,
                &json!({ "ok": true, "removed": removed, "pluginId": id }),
            )
        }
        "/api/m3-plugins/toggle" => {
            let enabled = body.get("enabled").and_then(Value::as_bool);
            let (Some(id), Some(enabled)) = (id, enabled) else {
                let refusal = "Fields \"pluginId\" and boolean \"enabled\" are required.";
                return Ok(error_of(400, refusal));
            };
            let changed = host.set_enabled(&id, enabled).await;
            done(changed.map_err(|error| (404, error)))
        }
        "/api/m3-plugins/reload" => {
            let listed = host.reload().await;
            let plugins = json!({
                "ok": true, "pluginsDir": listed.plugins_dir, "plugins": listed.plugins,
            });
            json_of(200, &plugins)
        }
        _ => {
            let Some(event) = text_of(&body, "event") else {
                return Ok(error_of(400, "Missing required field \"event\"."));
            };
            let payload = body.get("payload").and_then(Value::as_object);
            let message = bridge_event(&event, payload.cloned().unwrap_or_default());
            json_of(200, &json!({ "ok": true, "message": message }))
        }
    })
}

/// As `fetch` words it.
fn failure_of(error: &reqwest::Error) -> AssetResponse {
    let error = if error.is_timeout() {
        "The operation was aborted due to timeout"
    } else {
        "fetch failed"
    };
    error_of(502, &format!("Sidecar proxy error: {error}"))
}

async fn ask_sidecar(
    host: &PluginHost,
    id: &str,
    path: &str,
    request: &Request,
    body: Body,
) -> Answer {
    let mut port = host.programs.port(id);
    if port.is_none() {
        host.list().await;
        port = host.programs.port(id);
    }
    let Some(port) = port else {
        let refusal = format!("Sidecar for plugin \"{id}\" is not running.");
        return Ok(error_of(503, &refusal));
    };
    let path = path.trim_start_matches('/');
    let mut url = Url::parse(&format!("http://127.0.0.1:{port}/{path}")).map_err(|_| failed())?;
    url.set_query(request.url.query().filter(|query| !query.is_empty()));
    let method = request.parts.method.clone();
    let headers = &request.parts.headers;
    let accept = request_header(headers, "accept").unwrap_or_else(|| "*/*".to_owned());
    let has_body = method != Method::GET && method != Method::HEAD;
    let mut asked = host
        .programs
        .client
        .request(method, url)
        .timeout(SIDECAR_LIMIT)
        .header("accept", accept)
        // `fetch` decodes what it gets, and this client does not.
        .header("accept-encoding", "identity");
    if let Some(kind) = request_header(headers, "content-type") {
        asked = asked.header("content-type", kind);
    }
    if has_body {
        asked = asked.body(read_body(body, MAX_SIDECAR_BODY_BYTES).await?);
    }
    let answer = match asked.send().await {
        Ok(answer) => answer,
        Err(error) => return Ok(failure_of(&error)),
    };
    let status = answer.status().as_u16();
    let kind = request_header(answer.headers(), "content-type");
    let kind = kind.unwrap_or_else(|| "application/octet-stream".to_owned());
    Ok(match answer.bytes().await {
        Ok(bytes) => answer_of(status, kind, bytes.to_vec()),
        Err(error) => failure_of(&error),
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "plugins_tests.rs"]
mod tests;
