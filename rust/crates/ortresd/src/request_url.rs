#![allow(dead_code)]

//! Request URL helper ported from `apps/server/src/requestUrl.ts`.

use reqwest::Url;
use serde_json::Value;

/// `HttpServerRequest.toURL` honoring `X-Forwarded-Proto: https`.
pub fn request_url(request: &Value) -> Option<Url> {
    let headers = request.get("headers").and_then(Value::as_object);
    let host = headers
        .and_then(|headers| headers.get("host"))
        .and_then(Value::as_str)
        .unwrap_or("localhost");
    let original_url = request
        .get("originalUrl")
        .and_then(Value::as_str)
        .unwrap_or("");
    let inferred_https = original_url
        .get(..6)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("https:"));
    let mut protocol = match request.get("protocol").and_then(Value::as_str) {
        Some("https") => "https",
        Some("http") => "http",
        _ if inferred_https => "https",
        _ => "http",
    };
    if headers
        .and_then(|headers| headers.get("x-forwarded-proto"))
        .and_then(Value::as_str)
        == Some("https")
        && protocol != "https"
    {
        protocol = "https";
    }
    let url = request.get("url").and_then(Value::as_str).unwrap_or("");
    let base = Url::parse(&format!("{protocol}://{host}")).ok()?;
    let relative = if url.starts_with('/') {
        format!(".{url}")
    } else {
        url.to_string()
    };
    base.join(&relative).ok()
}
