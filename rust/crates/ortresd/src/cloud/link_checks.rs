//! The checks of `apps/server/src/cloud/linkChecks.ts` that no other file here has.

use ortres_shared::js_text::js_trim;
use reqwest::Url;
use serde_json::{Value, json};

/// `parseManagedEndpointLocalOrigin`: where the tunnel reaches this server.
pub struct LocalOrigin {
    pub http_base_url: String,
    pub ws_base_url: String,
    /// `RelayManagedEndpointOrigin`.
    pub origin: Value,
    is_loopback: bool,
}

impl LocalOrigin {
    pub fn parse(text: &str) -> Option<Self> {
        let url = Url::parse(text).ok()?;
        let is_bare = text == js_trim(text)
            && matches!(url.scheme(), "http" | "https")
            && url.username().is_empty()
            && url.password().is_none_or(str::is_empty)
            && url.path() == "/"
            && !text.contains(['?', '#']);
        if !is_bare {
            return None;
        }
        let http_base_url = url.origin().ascii_serialization();
        let host = url.host_str()?;
        Some(Self {
            // `http` becomes `ws`, and `https` becomes `wss`, with the same default ports.
            ws_base_url: http_base_url.replacen("http", "ws", 1),
            http_base_url,
            origin: json!({
                "localHttpHost": host,
                "localHttpPort": url.port_or_known_default()?,
            }),
            is_loopback: matches!(host, "127.0.0.1" | "[::1]" | "localhost"),
        })
    }

    pub fn is_loopback(&self) -> bool {
        self.is_loopback
    }
}
