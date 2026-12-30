//! `plugin.json` (`m3/plugin-host/manifest.ts`).

use indexmap::{IndexMap, IndexSet};
use ortres_shared::js_text::js_trim;
use serde::Serialize;
use serde_json::{Map, Value};

const SLOTS: [&str; 4] = ["sidebar-tab", "right-panel", "thread-toolbar", "modal"];
const DEFAULT_SLOT: &str = "right-panel";
const DEFAULT_ENTRY: &str = "index.html";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Program {
    pub command: String,
    pub args: Vec<String>,
    #[serde(skip_serializing_if = "IndexMap::is_empty")]
    pub env: IndexMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub health_path: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Runtime {
    Static { entry: String },
    Sidecar(Program),
}

impl Runtime {
    pub fn page() -> Self {
        Self::Static {
            entry: DEFAULT_ENTRY.to_owned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Manifest {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    pub runtime: Runtime,
    pub slots: Vec<String>,
    pub subscriptions: Vec<String>,
}

impl Manifest {
    /// What stands in the list for a folder whose `plugin.json` is refused.
    pub fn of_refused(folder: &str) -> Self {
        Self {
            id: sanitize_plugin_id(folder),
            name: folder.to_owned(),
            version: "0.0.0".to_owned(),
            description: None,
            author: None,
            icon: None,
            runtime: Runtime::page(),
            slots: vec![DEFAULT_SLOT.to_owned()],
            subscriptions: Vec::new(),
        }
    }
}

fn non_empty(value: Option<&Value>) -> Option<String> {
    let text = js_trim(value?.as_str()?);
    (!text.is_empty()).then(|| text.to_owned())
}

pub fn sanitize_plugin_id(raw: &str) -> String {
    let mut id = String::new();
    for c in js_trim(raw).to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '-') {
            id.push(c);
        } else if !id.ends_with(REPLACED) {
            id.push(REPLACED);
        }
    }
    let id = id.replace(REPLACED, "-");
    let id = id.trim_matches('-');
    if id.is_empty() {
        "plugin".to_owned()
    } else {
        id.to_owned()
    }
}

/// Stands for a run of refused characters until the id is whole, as a `-` of the text's own does
/// not join one.
const REPLACED: char = '\0';

fn read_runtime(raw: Option<&Value>) -> Result<Runtime, String> {
    let Some(raw) = raw.and_then(Value::as_object) else {
        return Ok(Runtime::page());
    };
    if raw.get("type").and_then(Value::as_str) == Some("sidecar") {
        return read_program(raw).map(Runtime::Sidecar);
    }
    let entry = non_empty(raw.get("entry")).unwrap_or_else(|| DEFAULT_ENTRY.to_owned());
    if entry.contains("..") || entry.starts_with(['/', '\\']) {
        let refusal =
            "Static runtime \"entry\" must be a relative path inside the plugin directory.";
        return Err(refusal.to_owned());
    }
    Ok(Runtime::Static { entry })
}

fn read_program(raw: &Map<String, Value>) -> Result<Program, String> {
    let command = non_empty(raw.get("command"))
        .ok_or("Sidecar runtime requires a non-empty \"command\".".to_owned())?;
    let args = raw.get("args").and_then(Value::as_array);
    let args = args.into_iter().flatten().filter_map(Value::as_str);
    let env = raw.get("env").and_then(Value::as_object);
    let env = env.into_iter().flatten();
    let env = env.filter_map(|(name, value)| Some((name.clone(), value.as_str()?.to_owned())));
    Ok(Program {
        command,
        args: args.map(str::to_owned).collect(),
        env: env.collect(),
        health_path: non_empty(raw.get("healthPath")),
    })
}

/// `folder` names a plugin whose file names none.
pub fn validate_plugin_manifest(raw: &Value, folder: &str) -> Result<Manifest, String> {
    let raw = raw
        .as_object()
        .ok_or("plugin.json must be a JSON object.".to_owned())?;
    let text = |name: &str| non_empty(raw.get(name));
    let id = text("id").or_else(|| text("name"));
    let id = sanitize_plugin_id(id.as_deref().unwrap_or(folder));
    let runtime = read_runtime(raw.get("runtime"))?;

    let slots = raw.get("slots").and_then(Value::as_array);
    let slots = slots.into_iter().flatten().filter_map(Value::as_str);
    let mut slots: IndexSet<&str> = slots.filter(|slot| SLOTS.contains(slot)).collect();
    if slots.is_empty() {
        slots.insert(DEFAULT_SLOT);
    }
    let subscriptions = raw.get("subscriptions").and_then(Value::as_array);
    let subscriptions = subscriptions.into_iter().flatten();
    let subscriptions: IndexSet<String> = subscriptions
        .filter_map(|name| non_empty(Some(name)))
        .collect();

    Ok(Manifest {
        name: text("name").unwrap_or_else(|| id.clone()),
        id,
        version: text("version").unwrap_or_else(|| "0.1.0".to_owned()),
        description: text("description"),
        author: text("author"),
        icon: text("icon"),
        runtime,
        slots: slots.into_iter().map(str::to_owned).collect(),
        subscriptions: subscriptions.into_iter().collect(),
    })
}
