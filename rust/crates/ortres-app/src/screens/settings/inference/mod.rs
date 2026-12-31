//! Settings → Local models (inference): model servers, local engines, and using a local model.
//! Follows `InferenceSettings.tsx`, `LocalEnginesSection.tsx`, the server dialogs and their logic
//! files. The running app reads the server; `fixture.json` is for tests and pictures.

mod health;
mod live;
pub(super) mod secret;
mod setup;
pub mod strings;
mod view;

pub(crate) use live::can_discover;
pub(crate) use setup::{Closed, LocalSetup};

pub use view::InferenceScreen;

use std::ops::Range;
use std::sync::Arc;

use gpui_kit::*;
use serde_json::{Map, Value, json};

use crate::theme::Theme;

pub use strings as copy;

pub type OnMutation = Arc<dyn Fn(&[(&str, Value)]) + Send + Sync>;
pub type OnEngineAction = Arc<dyn Fn(&str, &str) + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConnectionPhase {
    Connected,
    Disconnected,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScreenState {
    Loading,
    Disconnected,
    LacksInference,
    Empty,
    Ready,
}

#[derive(Clone, Debug, PartialEq)]
pub struct InferenceServer {
    pub id: String,
    pub display_name: Option<String>,
    pub base_url: String,
    pub enabled: bool,
    pub max_concurrency: Option<u64>,
    pub fallback_server_id: Option<String>,
    pub thinking_levels: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct InferenceServerDraft {
    pub name: String,
    pub base_url: String,
    pub enabled: bool,
    pub max_concurrency: String,
    pub fallback_server_id: String,
    pub thinking_levels: Vec<String>,
    /// Empty keeps the stored key.
    pub api_key: String,
}

impl Default for InferenceServerDraft {
    fn default() -> Self {
        Self {
            name: String::new(),
            base_url: String::new(),
            enabled: true,
            max_concurrency: String::new(),
            fallback_server_id: String::new(),
            thinking_levels: Vec::new(),
            api_key: String::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct DraftIssues {
    pub name: Option<String>,
    pub base_url: Option<String>,
    pub max_concurrency: Option<String>,
    pub fallback_server_id: Option<String>,
}

impl DraftIssues {
    pub fn is_empty(&self) -> bool {
        self.name.is_none()
            && self.base_url.is_none()
            && self.max_concurrency.is_none()
            && self.fallback_server_id.is_none()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ModelSnapshot {
    pub id: String,
    pub context_window: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ServerSnapshot {
    pub id: String,
    pub status: String,
    pub message: Option<String>,
    pub checked_at: Option<i64>,
    pub models: Vec<ModelSnapshot>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct EngineModel {
    pub id: String,
    pub loaded: bool,
    pub size_bytes: Option<u64>,
    pub quantization: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LocalEngine {
    pub kind: String,
    pub display_name: String,
    pub installed: bool,
    pub running: bool,
    pub gateway_linked: bool,
    pub version: Option<String>,
    pub install_hint: Option<String>,
    pub models: Vec<EngineModel>,
    pub recent_logs: Vec<String>,
    pub last_error: Option<String>,
    pub can_load: bool,
    pub can_delete: bool,
    pub can_pull: bool,
    pub launch_config: Value,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Hardware {
    pub cpu_cores: u32,
    pub total_memory_bytes: u64,
    pub free_memory_bytes: u64,
    pub cpu_model: Option<String>,
    pub gpu_name: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DiscoveredModel {
    pub id: String,
    pub context_window: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DiscoveredServer {
    pub base_url: String,
    pub engine: Option<String>,
    pub status: String,
    pub registered_server_id: Option<String>,
    pub api_protocols: Option<Vec<String>>,
    pub models: Vec<DiscoveredModel>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProviderInfo {
    pub driver: String,
    pub installed: bool,
    pub enabled: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AgentChoice {
    pub driver: String,
    pub label: String,
    pub unavailable_reason: Option<String>,
    pub unchecked: bool,
    pub experimental: bool,
    pub recommended: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct InferenceModel {
    pub environment_label: String,
    pub connection: ConnectionPhase,
    pub lacks_inference: bool,
    pub project_scoped: bool,
    pub can_write: bool,
    pub can_discover: bool,
    pub can_refresh: bool,
    pub loading: bool,
    pub refreshing: bool,
    pub notice: Option<String>,
    pub servers: Vec<InferenceServer>,
    pub snapshots: Vec<ServerSnapshot>,
    pub engines: Vec<LocalEngine>,
    pub hardware: Option<Hardware>,
    pub discovered: Vec<DiscoveredServer>,
    pub providers: Vec<ProviderInfo>,
    pub selected_server: Option<String>,
    pub local_setup_open: bool,
    pub dialog_open: bool,
    pub editing_server: Option<String>,
}

impl InferenceModel {
    pub fn from_fixture(value: &Value) -> Self {
        let environment = value
            .get("environment")
            .cloned()
            .unwrap_or_else(|| json!({}));
        let servers = value
            .get("inferenceServers")
            .and_then(Value::as_object)
            .map(|servers| {
                servers
                    .iter()
                    .map(|(id, config)| InferenceServer {
                        id: id.clone(),
                        display_name: config
                            .get("displayName")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        base_url: config
                            .get("baseUrl")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        enabled: config
                            .get("enabled")
                            .and_then(Value::as_bool)
                            .unwrap_or(true),
                        max_concurrency: config.get("maxConcurrency").and_then(Value::as_u64),
                        fallback_server_id: config
                            .get("fallbackServerId")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        thinking_levels: config
                            .get("thinkingLevels")
                            .and_then(Value::as_array)
                            .map(|levels| {
                                levels
                                    .iter()
                                    .filter_map(Value::as_str)
                                    .map(str::to_owned)
                                    .collect()
                            })
                            .unwrap_or_default(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self {
            environment_label: environment
                .get("label")
                .and_then(Value::as_str)
                .unwrap_or("This machine")
                .to_owned(),
            connection: if environment
                .get("connected")
                .and_then(Value::as_bool)
                .unwrap_or(true)
            {
                ConnectionPhase::Connected
            } else {
                ConnectionPhase::Disconnected
            },
            lacks_inference: environment
                .get("lacksInference")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            project_scoped: value
                .get("projectScoped")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            can_write: value
                .get("canWrite")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            can_discover: value
                .get("canDiscover")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            can_refresh: value
                .get("canRefresh")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            loading: value
                .get("loading")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            refreshing: false,
            notice: value
                .get("notice")
                .and_then(Value::as_str)
                .map(str::to_owned),
            servers,
            snapshots: value
                .get("snapshots")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .map(|item| ServerSnapshot {
                            id: string(item, "id"),
                            status: string(item, "status"),
                            message: optional_string(item, "message"),
                            checked_at: item.get("checkedAt").and_then(Value::as_i64),
                            models: item
                                .get("models")
                                .and_then(Value::as_array)
                                .map(|models| {
                                    models
                                        .iter()
                                        .map(|model| ModelSnapshot {
                                            id: string(model, "id"),
                                            context_window: model
                                                .get("contextWindow")
                                                .and_then(Value::as_u64),
                                        })
                                        .collect()
                                })
                                .unwrap_or_default(),
                        })
                        .collect()
                })
                .unwrap_or_default(),
            engines: value
                .get("engines")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .map(|item| LocalEngine {
                            kind: string(item, "kind"),
                            display_name: string(item, "displayName"),
                            installed: flag(item, "installed"),
                            running: flag(item, "running"),
                            gateway_linked: flag(item, "gatewayLinked"),
                            version: optional_string(item, "version"),
                            install_hint: optional_string(item, "installHint"),
                            models: item
                                .get("localModels")
                                .and_then(Value::as_array)
                                .map(|models| {
                                    models
                                        .iter()
                                        .map(|model| EngineModel {
                                            id: string(model, "id"),
                                            loaded: flag(model, "loaded"),
                                            size_bytes: model["sizeBytes"].as_u64(),
                                            quantization: optional_string(model, "quantization"),
                                        })
                                        .collect()
                                })
                                .unwrap_or_default(),
                            recent_logs: item
                                .get("recentLogs")
                                .and_then(Value::as_array)
                                .map(|logs| {
                                    logs.iter()
                                        .filter_map(Value::as_str)
                                        .map(str::to_owned)
                                        .collect()
                                })
                                .unwrap_or_default(),
                            last_error: optional_string(item, "lastError"),
                            can_load: item["capabilities"]["canLoadUnload"] == true,
                            can_delete: item["capabilities"]["canDeleteModels"] == true,
                            can_pull: item["capabilities"]["canPullModels"] == true,
                            launch_config: item["launchConfig"].clone(),
                        })
                        .collect()
                })
                .unwrap_or_default(),
            hardware: value
                .get("hardware")
                .and_then(Value::as_object)
                .map(|item| Hardware {
                    cpu_cores: item.get("cpuCores").and_then(Value::as_u64).unwrap_or(0) as u32,
                    total_memory_bytes: item
                        .get("totalMemoryBytes")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    free_memory_bytes: item
                        .get("freeMemoryBytes")
                        .and_then(Value::as_u64)
                        .unwrap_or(0),
                    cpu_model: item
                        .get("cpuModel")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    gpu_name: item
                        .get("gpuName")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                }),
            discovered: Vec::new(),
            providers: Vec::new(),
            selected_server: None,
            local_setup_open: false,
            dialog_open: false,
            editing_server: None,
        }
    }

    pub fn recorded() -> Self {
        Self::from_fixture(&serde_json::from_str(include_str!("fixture.json")).unwrap_or(json!({})))
    }

    pub fn page_state(&self) -> ScreenState {
        if self.loading {
            ScreenState::Loading
        } else if self.connection == ConnectionPhase::Disconnected {
            ScreenState::Disconnected
        } else if self.lacks_inference {
            ScreenState::LacksInference
        } else if self.servers.is_empty() {
            ScreenState::Empty
        } else {
            ScreenState::Ready
        }
    }

    pub fn read_only(&self) -> bool {
        !self.can_write || self.project_scoped
    }

    pub fn display_name(&self, server: &InferenceServer) -> String {
        inference_server_display_name(&server.id, server.display_name.as_deref())
    }

    pub fn snapshot(&self, id: &str) -> Option<&ServerSnapshot> {
        self.snapshots.iter().find(|snapshot| snapshot.id == id)
    }

    pub fn details(&self, server: &InferenceServer) -> Vec<String> {
        let mut details = vec![server.base_url.clone()];
        if let Some(snapshot) = self.snapshot(&server.id) {
            details.push(status_label(&snapshot.status).to_owned());
            if let Some(models) = model_count(snapshot.models.len()) {
                details.push(models);
            }
        } else if server.enabled {
            details.push(copy::NOT_CHECKED.to_owned());
        }
        if let Some(fallback) = fallback_description(server, &self.servers) {
            details.push(fallback);
        }
        details
    }

    pub fn visible_engines(&self, scroll_top: f32, viewport_height: f32) -> Range<usize> {
        visible_range(scroll_top, viewport_height, 64.0, self.engines.len())
    }

    /// The one mutation path: validates and sends one `inferenceServers` settings patch.
    pub fn save_server(
        &mut self,
        draft: &InferenceServerDraft,
        on_mutation: &OnMutation,
    ) -> Result<(), DraftIssues> {
        let target = self.editing_server.clone();
        let existing: Vec<&str> = self
            .servers
            .iter()
            .filter(|server| target.as_deref() != Some(server.id.as_str()))
            .map(|server| server.id.as_str())
            .collect();
        let existing_ids = existing.into_iter().collect();
        let saved = inference_server_from_draft(draft, &existing_ids, target.as_deref())?;
        if self.read_only() {
            return Ok(());
        }
        let (id, config) = saved;
        let mut map = Map::new();
        map.insert(id.clone(), config.clone());
        if let Some(previous) = target.as_deref().filter(|previous| *previous != id) {
            map.insert(previous.to_owned(), Value::Null);
        }
        if let Some(existing) = self.servers.iter_mut().find(|server| server.id == id) {
            *existing = server_from_config(&id, &config);
        } else {
            self.servers.push(server_from_config(&id, &config));
        }
        if let Some(previous) = target.filter(|previous| *previous != id) {
            self.servers.retain(|server| server.id != previous);
        }
        self.dialog_open = false;
        self.editing_server = None;
        on_mutation(&[("inferenceServers", Value::Object(map))]);
        Ok(())
    }

    pub fn remove_server(&mut self, id: &str, on_mutation: &OnMutation) {
        if self.read_only() {
            return;
        }
        let patch = inference_server_removal_patch(&self.servers, id);
        self.servers.retain(|server| server.id != id);
        on_mutation(&[("inferenceServers", patch)]);
    }

    pub fn set_server_enabled(&mut self, id: &str, enabled: bool, on_mutation: &OnMutation) {
        if self.read_only() {
            return;
        }
        let Some(server) = self.servers.iter_mut().find(|server| server.id == id) else {
            return;
        };
        server.enabled = enabled;
        on_mutation(&[(
            "inferenceServers",
            json!({ id: server_config_value(server) }),
        )]);
    }

    pub fn controls_engine(&self) -> bool {
        !self.read_only()
    }

    pub fn engine_actions(&self, engine: &LocalEngine) -> Vec<&'static str> {
        if !self.controls_engine() {
            return Vec::new();
        }
        let mut actions = Vec::new();
        if engine.running {
            actions.push("restart");
            actions.push("stop");
        } else {
            actions.push("start");
        }
        if engine.installed {
            actions.push("options");
        }
        if engine.installed {
            actions.push("update");
        }
        if !engine.recent_logs.is_empty() {
            actions.push("logs");
        }
        actions
    }

    pub fn agent_choices(&self, server: &DiscoveredServer) -> Vec<AgentChoice> {
        local_model_agent_choices(server, &self.providers, &self.environment_label)
    }

    pub fn move_selection(&mut self, delta: i32) {
        if self.servers.is_empty() {
            self.selected_server = None;
            return;
        }
        let current = self
            .servers
            .iter()
            .position(|server| Some(&server.id) == self.selected_server.as_ref())
            .map(|index| index as i32)
            .unwrap_or(0);
        let next = (current + delta).clamp(0, self.servers.len() as i32 - 1) as usize;
        self.selected_server = Some(self.servers[next].id.clone());
    }

    pub fn escape(&mut self) {
        if self.dialog_open {
            self.dialog_open = false;
            self.editing_server = None;
        } else if self.local_setup_open {
            self.local_setup_open = false;
        }
    }
}

fn string(value: &Value, key: &str) -> String {
    value
        .get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn optional_string(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn flag(value: &Value, key: &str) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(false)
}

pub fn server_config_value(server: &InferenceServer) -> Value {
    let mut value = json!({
        "baseUrl": server.base_url.clone(),
        "enabled": server.enabled,
    });
    if let Some(name) = &server.display_name {
        value["displayName"] = json!(name);
    }
    if let Some(concurrency) = server.max_concurrency {
        value["maxConcurrency"] = json!(concurrency);
    }
    if let Some(fallback) = &server.fallback_server_id {
        value["fallbackServerId"] = json!(fallback);
    }
    if !server.thinking_levels.is_empty() {
        value["thinkingLevels"] = json!(server.thinking_levels);
    }
    value
}

fn server_from_config(id: &str, config: &Value) -> InferenceServer {
    InferenceServer {
        id: id.to_owned(),
        display_name: optional_string(config, "displayName"),
        base_url: string(config, "baseUrl"),
        enabled: flag(config, "enabled"),
        max_concurrency: config.get("maxConcurrency").and_then(Value::as_u64),
        fallback_server_id: optional_string(config, "fallbackServerId"),
        thinking_levels: config
            .get("thinkingLevels")
            .and_then(Value::as_array)
            .map(|levels| {
                levels
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
    }
}

pub fn normalize_inference_server_base_url(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(copy::ERROR_ENTER_URL.to_owned());
    }
    let (scheme, rest) = trimmed
        .split_once("://")
        .ok_or_else(|| copy::ERROR_FULL_URL.to_owned())?;
    if scheme != "http" && scheme != "https" {
        return Err(copy::ERROR_HTTP_URL.to_owned());
    }
    let without_fragment = if let Some((before, _)) = rest.split_once('#') {
        before
    } else {
        rest
    };
    if trimmed.contains('#') {
        return Err(copy::ERROR_FRAGMENT.to_owned());
    }
    let (authority, path) = match without_fragment.split_once('/') {
        Some((authority, path)) => (authority, format!("/{path}")),
        None => (without_fragment, String::new()),
    };
    if authority.is_empty() {
        return Err(copy::ERROR_FULL_URL.to_owned());
    }
    if authority.contains('@') {
        return Err(copy::ERROR_CREDENTIALS.to_owned());
    }
    if trimmed.contains('?') {
        return Err(copy::ERROR_QUERY.to_owned());
    }
    let path = path.trim_end_matches('/');
    let path = if path.is_empty() { "/v1" } else { path };
    Ok(format!("{scheme}://{authority}{path}"))
}

pub fn inference_server_id_from_name(name: &str) -> Option<String> {
    let mut slug = String::new();
    let mut last_dash = false;
    for ch in name.to_lowercase().chars() {
        if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            slug.push(ch);
            last_dash = false;
        } else if !last_dash && !slug.is_empty() {
            slug.push('-');
            last_dash = true;
        }
    }
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() {
        return None;
    }
    if !slug.starts_with(|ch: char| ch.is_ascii_lowercase()) {
        slug = format!("server-{slug}");
    }
    slug.truncate(64);
    while slug.ends_with('-') {
        slug.pop();
    }
    Some(slug)
}

pub fn inference_server_display_name(id: &str, display_name: Option<&str>) -> String {
    display_name
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(id)
        .to_owned()
}

pub fn inference_server_from_draft(
    draft: &InferenceServerDraft,
    existing_ids: &std::collections::BTreeSet<&str>,
    editing: Option<&str>,
) -> Result<(String, Value), DraftIssues> {
    let mut issues = DraftIssues::default();
    let base_url = match normalize_inference_server_base_url(&draft.base_url) {
        Ok(url) => Some(url),
        Err(message) => {
            issues.base_url = Some(message);
            None
        }
    };
    let name = draft.name.trim();
    let id = if let Some(editing) = editing {
        Some(editing.to_owned())
    } else {
        let host = base_url
            .as_deref()
            .and_then(|url| url.split("://").nth(1))
            .and_then(|rest| rest.split('/').next())
            .map(|authority| authority.split(':').next().unwrap_or(authority))
            .unwrap_or("");
        let source = if name.is_empty() { host } else { name };
        let id = inference_server_id_from_name(source);
        if id.is_none() && !name.is_empty() {
            issues.name = Some(copy::ERROR_NAME_DIGIT.to_owned());
        } else if id.as_deref().is_some_and(|id| existing_ids.contains(id)) {
            issues.name = Some(copy::ERROR_NAME_EXISTS.to_owned());
        }
        id
    };
    let concurrency_text = draft.max_concurrency.trim();
    let max_concurrency = if concurrency_text.is_empty() {
        None
    } else {
        match concurrency_text.parse::<u64>() {
            Ok(value) if value >= 1 && value.to_string() == concurrency_text => Some(value),
            _ => {
                issues.max_concurrency = Some(copy::ERROR_CONCURRENCY.to_owned());
                None
            }
        }
    };
    let fallback = if draft.fallback_server_id.is_empty() {
        None
    } else {
        Some(draft.fallback_server_id.as_str())
    };
    if let Some(fallback) = fallback
        && (Some(fallback) == id.as_deref() || !existing_ids.contains(fallback))
    {
        issues.fallback_server_id = Some(copy::ERROR_FALLBACK.to_owned());
    }
    if !issues.is_empty() || id.is_none() || base_url.is_none() {
        return Err(issues);
    }
    let id = id.unwrap_or_default();
    let mut config = json!({
        "baseUrl": base_url.unwrap_or_default(),
        "apiKey": draft.api_key.trim(),
        "enabled": draft.enabled,
    });
    if !name.is_empty() {
        config["displayName"] = json!(name);
    }
    if let Some(concurrency) = max_concurrency {
        config["maxConcurrency"] = json!(concurrency);
    }
    if let Some(fallback) = fallback {
        config["fallbackServerId"] = json!(fallback);
    }
    if !draft.thinking_levels.is_empty() {
        config["thinkingLevels"] = json!(ordered_thinking_levels(&draft.thinking_levels));
    }
    Ok((id, config))
}

fn ordered_thinking_levels(levels: &[String]) -> Vec<String> {
    let order = ["minimal", "low", "medium", "high", "xhigh", "max"];
    let mut result: Vec<String> = order
        .iter()
        .filter(|level| levels.iter().any(|value| value == *level))
        .map(|level| (*level).to_owned())
        .collect();
    for level in levels {
        if !result.contains(level) {
            result.push(level.clone());
        }
    }
    result
}

pub fn inference_server_removal_patch(servers: &[InferenceServer], id: &str) -> Value {
    let mut patch = Map::new();
    patch.insert(id.to_owned(), Value::Null);
    for server in servers {
        if server.id != id && server.fallback_server_id.as_deref() == Some(id) {
            let mut config = server_config_value(server);
            if let Some(object) = config.as_object_mut() {
                object.remove("fallbackServerId");
            }
            patch.insert(server.id.clone(), config);
        }
    }
    Value::Object(patch)
}

pub fn fallback_description(
    server: &InferenceServer,
    servers: &[InferenceServer],
) -> Option<String> {
    let fallback = server.fallback_server_id.as_deref()?;
    let target = servers.iter().find(|candidate| candidate.id == fallback);
    let name = target
        .map(|target| inference_server_display_name(&target.id, target.display_name.as_deref()))
        .unwrap_or_else(|| fallback.to_owned());
    Some(format!("Fallback: {name}"))
}

pub fn status_label(status: &str) -> &'static str {
    match status {
        "checking" => "Checking",
        "ready" => "Ready",
        "unreachable" => "Unreachable",
        "error" => "Error",
        _ => "Not checked yet.",
    }
}

fn model_count(count: usize) -> Option<String> {
    match count {
        0 => None,
        1 => Some("1 model".to_owned()),
        _ => Some(format!("{count} models")),
    }
}

pub fn known_model_ids(
    snapshots: &[ServerSnapshot],
    server_id: &str,
    selections: &[Option<String>],
) -> Vec<String> {
    let mut ids: Vec<String> = snapshots
        .iter()
        .filter(|snapshot| snapshot.id == server_id)
        .flat_map(|snapshot| snapshot.models.iter().map(|model| model.id.clone()))
        .collect();
    for selection in selections.iter().flatten() {
        if !ids.contains(selection) {
            ids.push(selection.clone());
        }
    }
    ids
}

pub fn local_model_agent_choices(
    server: &DiscoveredServer,
    providers: &[ProviderInfo],
    machine_label: &str,
) -> Vec<AgentChoice> {
    const AGENTS: [(&str, &str, &str); 4] = [
        ("pi", "Pi", "chat-completions"),
        ("omp", "OMP", "chat-completions"),
        ("opencode", "OpenCode", "chat-completions"),
        ("codex", "Codex", "responses"),
    ];
    let protocols = server.api_protocols.as_deref().unwrap_or(&[]);
    let mut choices: Vec<AgentChoice> = AGENTS
        .iter()
        .map(|(driver, label, protocol)| {
            let checked: Vec<&ProviderInfo> = providers
                .iter()
                .filter(|provider| provider.driver == *driver && provider.enabled)
                .collect();
            let installed = checked.iter().any(|provider| provider.installed);
            let unchecked = checked.is_empty();
            let protocol_label = if *protocol == "responses" {
                "OpenAI Responses"
            } else {
                "OpenAI Chat Completions"
            };
            let unavailable_reason = if !installed && !unchecked {
                Some(format!("{label} is not installed on {machine_label}."))
            } else if !protocols.iter().any(|value| value == protocol) {
                Some(format!(
                    "The server did not confirm the {protocol_label} API {label} needs."
                ))
            } else {
                None
            };
            AgentChoice {
                driver: (*driver).to_owned(),
                label: (*label).to_owned(),
                unavailable_reason,
                unchecked,
                experimental: *driver == "codex",
                recommended: false,
            }
        })
        .collect();
    let usable: Vec<&AgentChoice> = choices
        .iter()
        .filter(|choice| choice.unavailable_reason.is_none())
        .collect();
    let recommended = usable
        .iter()
        .find(|choice| !choice.unchecked && !choice.experimental)
        .or_else(|| usable.iter().find(|choice| !choice.experimental))
        .or_else(|| usable.first())
        .map(|choice| choice.driver.clone());
    for choice in &mut choices {
        choice.recommended = Some(&choice.driver) == recommended.as_ref();
    }
    choices
}

/// Returns only the rows a viewport shows, so long lists do not build every row.
pub fn visible_range(
    scroll_top: f32,
    viewport_height: f32,
    row_height: f32,
    total: usize,
) -> Range<usize> {
    if total == 0 || viewport_height <= 0.0 || row_height <= 0.0 {
        return 0..0;
    }
    let first = ((scroll_top / row_height).floor().max(0.0) as usize).min(total);
    let visible = (viewport_height / row_height).ceil().max(1.0) as usize;
    let end = (first + visible).min(total);
    first..end
}

/// Opens a window showing the screen with the recorded fixture; returns the window and screen.
pub fn open_screen(
    cx: &mut App,
    theme: Theme,
    model: InferenceModel,
    on_mutation: OnMutation,
    on_engine_action: OnEngineAction,
) -> Task<Result<(AnyWindowHandle, Entity<InferenceScreen>)>> {
    gpui_kit::open_window(WindowOptions::default(), cx, move |_, cx| {
        let theme = theme.clone();
        let model = model.clone();
        let on_mutation = Arc::clone(&on_mutation);
        let on_engine_action = Arc::clone(&on_engine_action);
        cx.new(move |_| InferenceScreen::new(theme, model, on_mutation, on_engine_action))
    })
}

pub const SCREEN_ID: &str = "S14";
pub const IMPLEMENTED: bool = true;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    let theme = shell.theme().clone();
    shell.view("main", SCREEN_ID, window, cx, |_, cx| {
        InferenceScreen::live(theme, cx)
    })
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "tests.rs"]
mod tests;
