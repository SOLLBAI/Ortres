//! Port of `apps/server/src/preview/ServerBrowser.ts` lines 2192–2199: `resolveNavigationUrl`.

use ortres_shared::preview::normalize_preview_url;
use serde_json::Value;

fn normalized(url: &str) -> Result<String, String> {
    normalize_preview_url(url).map_err(|error| error.message())
}

/// `resolveNavigationUrl`.
pub fn resolve_navigation_url(input: &Value) -> Result<String, String> {
    if let Some(url) = input.get("url").and_then(Value::as_str) {
        return normalized(url);
    }
    let target = input.get("target").cloned().unwrap_or(Value::Null);
    if target.get("kind").and_then(Value::as_str) == Some("url") {
        let url = target
            .get("url")
            .and_then(Value::as_str)
            .unwrap_or_default();
        return normalized(url);
    }

    let path = target
        .get("path")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let separator = if path.is_empty() || path.starts_with('/') {
        ""
    } else {
        "/"
    };
    let protocol = target
        .get("protocol")
        .and_then(Value::as_str)
        .unwrap_or("http");
    let port = target
        .get("port")
        .and_then(Value::as_u64)
        .map(|port| port.to_string())
        .unwrap_or_default();
    Ok(format!("{protocol}://localhost:{port}{separator}{path}"))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;
    use serde_json::json;

    use super::*;

    #[test]
    fn resolves_url_inputs_and_url_targets_through_normalize_preview_url() {
        assert_eq!(
            resolve_navigation_url(&json!({ "url": "127.0.0.2:3000/path" })),
            Ok("http://127.0.0.2:3000/path".to_owned())
        );
        assert_eq!(
            resolve_navigation_url(&json!({
                "target": { "kind": "url", "url": "https://example.com/docs" }
            })),
            Ok("https://example.com/docs".to_owned())
        );
    }

    #[test]
    fn builds_environment_port_urls_with_default_and_explicit_protocol() {
        assert_eq!(
            resolve_navigation_url(&json!({
                "target": { "kind": "environment-port", "port": 5173, "path": "/settings?tab=account" }
            })),
            Ok("http://localhost:5173/settings?tab=account".to_owned())
        );
        assert_eq!(
            resolve_navigation_url(&json!({
                "target": {
                    "kind": "environment-port",
                    "port": 8443,
                    "protocol": "https",
                    "path": "/"
                }
            })),
            Ok("https://localhost:8443/".to_owned())
        );
        assert_eq!(
            resolve_navigation_url(&json!({
                "target": { "kind": "environment-port", "port": 5173 }
            })),
            Ok("http://localhost:5173".to_owned())
        );
    }

    #[test]
    fn prefixes_a_missing_slash_in_target_path() {
        assert_eq!(
            resolve_navigation_url(&json!({
                "target": { "kind": "environment-port", "port": 5173, "path": "settings" }
            })),
            Ok("http://localhost:5173/settings".to_owned())
        );
    }

    #[test]
    fn rejects_invalid_urls() {
        let direct = resolve_navigation_url(&json!({ "url": "about:blank" }));
        assert!(direct.unwrap_err().contains("http(s)"));
        let targeted = resolve_navigation_url(&json!({
            "target": { "kind": "url", "url": "about:blank" }
        }));
        assert!(targeted.unwrap_err().contains("http(s)"));
    }
}
