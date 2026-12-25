#![allow(dead_code)]

//! The `localEngines.*` RPCs, as apps/server/src/ws.ts answers them, and their inputs in
//! packages/contracts/src/localEngines.ts. Node's manager must never hold an engine of its own
//! beside this one, so every input its contract takes is answered here, and Node passes on what
//! reaches it (`internal.localEngines.*`).

use std::sync::Arc;

use futures::FutureExt;
use ortres_protocol::Failure;
use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value, json};

use super::control::{LocalEngineControlAction, LocalEngineModelAction};
use super::{LOCAL_ENGINES, LocalEngineManager};
use crate::inference::js_number;
use crate::local_engine_adapters::LOCAL_ENGINE_ADAPTERS;
use crate::methods::{HandBack, hand_back_because};

pub const LOCAL_ENGINES_LIST: &str = "localEngines.list";
pub const LOCAL_ENGINES_CONTROL: &str = "localEngines.control";
pub const LOCAL_ENGINES_UPDATE: &str = "localEngines.update";
pub const LOCAL_ENGINES_MANAGE_MODEL: &str = "localEngines.manageModel";
pub const LOCAL_ENGINES_SAVE_CONFIG: &str = "localEngines.saveConfig";
pub const LOCAL_ENGINES_GET_LOGS: &str = "localEngines.getLogs";

/// Each method and its scope.
pub const UNARY: [(&str, &str); 6] = [
    (LOCAL_ENGINES_LIST, "orchestration:read"),
    (LOCAL_ENGINES_CONTROL, "providers:manage"),
    (LOCAL_ENGINES_UPDATE, "providers:manage"),
    (LOCAL_ENGINES_MANAGE_MODEL, "providers:manage"),
    (LOCAL_ENGINES_SAVE_CONFIG, "settings:write"),
    (LOCAL_ENGINES_GET_LOGS, "orchestration:read"),
];

/// The largest integer `Schema.Int` takes.
const MAX_SAFE_INTEGER: f64 = 9_007_199_254_740_991.0;

/// `LocalEngineLaunchConfig`, in the order its encoder writes the keys.
const LAUNCH_CONFIG_FIELDS: [&str; 11] = [
    "port",
    "host",
    "model",
    "contextLength",
    "gpuLayers",
    "kvCacheQuant",
    "memoryLimitGb",
    "parallelSlots",
    "flashAttention",
    "extraArgs",
    "autoRegister",
];
const KV_CACHE_QUANTS: [&str; 5] = ["f16", "q8_0", "q4_0", "fp8", "auto"];

/// `NonNegativeInt`.
fn non_negative_int(value: &Value) -> Option<u64> {
    let number = value.as_f64()?;
    let valid = number.fract() == 0.0 && (0.0..=MAX_SAFE_INTEGER).contains(&number);
    valid.then_some(number as u64)
}

/// `TrimmedNonEmptyString`.
fn trimmed(value: &Value) -> Option<String> {
    let text = js_trim(value.as_str()?);
    (!text.is_empty()).then(|| text.to_owned())
}

fn launch_config_field(key: &str, value: &Value) -> Option<Value> {
    match key {
        "host" => trimmed(value).map(Value::from),
        "model" | "extraArgs" => value.as_str().map(Value::from),
        "kvCacheQuant" => (KV_CACHE_QUANTS.contains(&value.as_str()?)).then(|| value.clone()),
        "memoryLimitGb" => {
            let number = value.as_f64()?;
            Some(js_number(number).unwrap_or_else(|| value.clone()))
        }
        "flashAttention" | "autoRegister" => value.as_bool().map(Value::from),
        _ => non_negative_int(value).map(Value::from),
    }
}

/// What `read_launch_config` kept, and whether it refused a field.
pub(super) struct LaunchConfig {
    pub(super) fields: Map<String, Value>,
    pub(super) valid: bool,
}

/// The fields of a `LocalEngineLaunchConfig` that it takes.
pub(super) fn read_launch_config(config: &Value) -> LaunchConfig {
    let mut read = LaunchConfig {
        fields: Map::new(),
        valid: config.is_object(),
    };
    for key in LAUNCH_CONFIG_FIELDS {
        let Some(value) = config.get(key) else {
            continue;
        };
        match launch_config_field(key, value) {
            Some(value) => {
                read.fields.insert(key.to_owned(), value);
            }
            None => read.valid = false,
        }
    }
    read
}

fn launch_config(config: &Value) -> Option<Map<String, Value>> {
    let read = read_launch_config(config);
    read.valid.then_some(read.fields)
}

enum Call {
    List {
        fresh: bool,
    },
    Control {
        action: LocalEngineControlAction,
        launch_config: Option<Map<String, Value>>,
    },
    Update,
    ManageModel {
        action: LocalEngineModelAction,
        model: String,
    },
    SaveConfig {
        launch_config: Map<String, Value>,
    },
    GetLogs {
        limit: Option<u64>,
    },
}

/// The engine and the call `payload` asks for; `None` when the method's input schema refuses it.
fn read(tag: &str, payload: &Value) -> Option<(&'static str, Call)> {
    payload.as_object()?;
    if tag == LOCAL_ENGINES_LIST {
        let fresh = payload.get("fresh").map_or(Some(false), Value::as_bool)?;
        return Some(("", Call::List { fresh }));
    }
    let kind = payload.get("kind")?.as_str()?;
    let adapter = (LOCAL_ENGINE_ADAPTERS.iter()).find(|adapter| adapter.kind == kind)?;
    let call = match tag {
        LOCAL_ENGINES_CONTROL => Call::Control {
            action: match payload.get("action")?.as_str()? {
                "start" => LocalEngineControlAction::Start,
                "stop" => LocalEngineControlAction::Stop,
                "restart" => LocalEngineControlAction::Restart,
                _ => return None,
            },
            launch_config: match payload.get("launchConfig") {
                None => None,
                Some(config) => Some(launch_config(config)?),
            },
        },
        LOCAL_ENGINES_UPDATE => Call::Update,
        LOCAL_ENGINES_MANAGE_MODEL => Call::ManageModel {
            action: match payload.get("action")?.as_str()? {
                "pull" => LocalEngineModelAction::Pull,
                "load" => LocalEngineModelAction::Load,
                "unload" => LocalEngineModelAction::Unload,
                "delete" => LocalEngineModelAction::Delete,
                _ => return None,
            },
            model: trimmed(payload.get("model")?)?,
        },
        LOCAL_ENGINES_SAVE_CONFIG => Call::SaveConfig {
            launch_config: launch_config(payload.get("launchConfig")?)?,
        },
        LOCAL_ENGINES_GET_LOGS => Call::GetLogs {
            limit: match payload.get("limit") {
                None => None,
                Some(limit) => Some(non_negative_int(limit)?),
            },
        },
        _ => return None,
    };
    Some((adapter.kind, call))
}

pub fn is_valid_input(tag: &str, payload: &Value) -> bool {
    read(tag, payload).is_some()
}

/// `answer` of this server's manager.
pub async fn answer_here(tag: &str, payload: &Value) -> Result<Value, Failure> {
    match LOCAL_ENGINES.get() {
        Some(manager) => answer(tag, manager, payload).await,
        None => Err(Failure::Die(json!("The local engines are not ready yet"))),
    }
}

pub async fn answer(
    tag: &str,
    manager: &Arc<LocalEngineManager>,
    payload: &Value,
) -> Result<Value, Failure> {
    let (kind, call) = read(tag, payload).ok_or_else(|| hand_back_because(HandBack::Gate))?;
    let manager = Arc::clone(manager);
    // An interrupted request must not leave a half-started engine, so it has its own task.
    let answered = tokio::spawn(async move {
        match call {
            Call::List { fresh } => Ok(manager.list(fresh).await),
            Call::Control {
                action,
                launch_config,
            } => (manager.control(kind, action, launch_config.as_ref())).await,
            Call::Update => {
                let updating = Arc::clone(&manager);
                let work = async move { updating.update(kind).await };
                manager.join(format!("update {kind}"), work.boxed()).await
            }
            Call::ManageModel { action, model } => {
                let key = format!("{action:?} {kind} {model}");
                let changing = Arc::clone(&manager);
                let work = async move { changing.manage_model(kind, action, &model).await };
                manager.join(key, work.boxed()).await
            }
            Call::SaveConfig { launch_config } => {
                Ok(manager.save_config(kind, &launch_config).await)
            }
            Call::GetLogs { limit } => {
                let limit = limit.map(|limit| usize::try_from(limit).unwrap_or(usize::MAX));
                Ok(manager.get_logs(kind, limit))
            }
        }
    });
    match answered.await {
        Ok(answer) => answer.map_err(|error| Failure::Fail(error.to_wire())),
        Err(join) => Err(Failure::Die(json!(join.to_string()))),
    }
}
