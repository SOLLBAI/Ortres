//! What `GET /api/m3-plugins` answers.

use serde::Deserialize;
use serde_json::Value;

use super::strings;

/// The folder the web names before a server has answered.
pub const DEFAULT_DIR: &str = "~/.m3/plugins";

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct List {
    pub plugins_dir: String,
    pub plugins: Vec<Plugin>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Plugin {
    pub manifest: Manifest,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub entry_url: Option<String>,
    #[serde(default)]
    pub sidecar_port: Option<u16>,
    #[serde(default)]
    pub error_message: Option<String>,
}

#[derive(Deserialize)]
pub struct Manifest {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: Option<String>,
    pub runtime: Runtime,
    #[serde(default)]
    pub slots: Vec<String>,
    #[serde(default)]
    pub subscriptions: Vec<String>,
}

#[derive(Deserialize)]
pub struct Runtime {
    #[serde(rename = "type")]
    pub kind: String,
}

impl Plugin {
    /// Counted on the rail.
    pub fn active(&self) -> bool {
        self.enabled && self.entry_url.is_some()
    }

    /// `v1.0.0 · sidecar :4100`
    pub fn about(&self) -> String {
        let port = self.sidecar_port.map(|port| format!(" :{port}"));
        format!(
            "v{} · {}{}",
            self.manifest.version,
            self.manifest.runtime.kind,
            port.unwrap_or_default()
        )
    }

    /// `Slots: modal · Events: *`
    pub fn hooks(&self) -> String {
        let mut line = strings::SLOTS.replace("{slots}", &self.manifest.slots.join(", "));
        if !self.manifest.subscriptions.is_empty() {
            let events = self.manifest.subscriptions.join(", ");
            line.push_str(" · ");
            line.push_str(&strings::EVENTS.replace("{events}", &events));
        }
        line
    }
}

/// The server's own words for a refusal, else `fallback` with the status.
pub fn failure(status: u16, body: &Value, fallback: &str) -> String {
    let said = body.get("error").and_then(Value::as_str);
    match said.filter(|said| !said.trim().is_empty()) {
        Some(said) => said.to_owned(),
        None => format!("{fallback} ({status})"),
    }
}
