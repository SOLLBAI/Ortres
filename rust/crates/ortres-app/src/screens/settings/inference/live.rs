//! The page on the active server: the settings' model servers and `localEngines.*`.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use gpui_kit::*;
use serde_json::{Map, Value, json};

use super::super::connected::{Notice, ServerState, holds_scope, ready_config, update_settings};
use super::view::{Found, InferenceScreen, Open};
use super::{InferenceModel, OnMutation, copy, health};
use crate::data::required_scopes;
use crate::live::{self, Live};
use crate::theme::Theme;

fn can(method: &str, cx: &App) -> bool {
    required_scopes(method, &json!({}))
        .into_iter()
        .all(|scope| holds_scope(scope, cx))
}

/// Whether "Use a local model" is offered to this connection.
pub(crate) fn can_discover(cx: &App) -> bool {
    can("server.discoverInferenceServers", cx)
}

/// The model the configuration describes; engines come from their own call.
pub fn server_model(config: &Value) -> InferenceModel {
    let snapshots: Vec<Value> = config["inferenceServers"]
        .as_array()
        .into_iter()
        .flatten()
        .map(snapshot_value)
        .collect();
    InferenceModel::from_fixture(&json!({
        "environment": {
            "label": config["environment"]["label"],
            "connected": true,
            "lacksInference": config.get("inferenceServers").is_none(),
        },
        "inferenceServers": config["settings"]["inferenceServers"],
        "snapshots": snapshots,
    }))
}

fn snapshot_value(snapshot: &Value) -> Value {
    let mut snapshot = snapshot.clone();
    for model in snapshot["models"].as_array_mut().into_iter().flatten() {
        let served = &model["servedContextWindow"];
        let window = if served.is_null() {
            model["trainedContextWindow"].clone()
        } else {
            served.clone()
        };
        model["contextWindow"] = window;
    }
    snapshot
}

fn engine_value(engine: &Value) -> Value {
    let mut engine = engine.clone();
    engine["gatewayLinked"] = json!(engine["registeredServerId"].is_string());
    engine
}

/// The engines and hardware of a `localEngines.list` answer.
pub fn engines_model(result: &Value) -> InferenceModel {
    let engines: Vec<Value> = result["engines"]
        .as_array()
        .into_iter()
        .flatten()
        .map(engine_value)
        .collect();
    InferenceModel::from_fixture(&json!({
        "engines": engines,
        "hardware": result["hardware"],
    }))
}

/// A settings patch over the stored entries: what the dialog does not show stays, and so does a
/// stored key when none was typed.
pub fn merged_servers(stored: &Value, patch: &Value) -> Value {
    let mut merged = Map::new();
    for (id, entry) in patch.as_object().into_iter().flatten() {
        let Some(entry) = entry.as_object() else {
            merged.insert(id.clone(), Value::Null);
            continue;
        };
        let mut config = stored[id].as_object().cloned().unwrap_or_default();
        for key in [
            "displayName",
            "maxConcurrency",
            "fallbackServerId",
            "thinkingLevels",
        ] {
            config.remove(key);
        }
        for (key, value) in entry {
            if key == "apiKey" && value == "" && config.contains_key(key) {
                continue;
            }
            config.insert(key.clone(), value.clone());
        }
        merged.insert(id.clone(), Value::Object(config));
    }
    Value::Object(merged)
}

impl InferenceScreen {
    pub fn live(theme: Theme, cx: &mut Context<Self>) -> Self {
        let model = InferenceModel::from_fixture(&json!({ "loading": true }));
        let mut screen = Self::new(theme, model, Arc::new(|_| {}), Arc::new(|_, _| {}));
        screen.live = Some(cx.observe_global::<Live>(Self::follow));
        // "Checked 2m ago" grows older while the server sends nothing.
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor()
                    .timer(Duration::from_secs(60))
                    .await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();
        screen.follow(cx);
        screen
    }

    fn follow(&mut self, cx: &mut Context<Self>) {
        let ready = ServerState::read(cx) == ServerState::Ready;
        let Some(config) = ready_config(cx).filter(|_| ready) else {
            self.listed = false;
            cx.notify();
            return;
        };
        self.snapshots_raw = config["inferenceServers"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        self.probe_interval = health::probe_interval(&config["settings"]);
        let mut model = server_model(&config);
        model.can_write = can("server.updateSettings", cx) || holds_scope("providers:manage", cx);
        model.can_refresh = can("server.refreshInferenceServers", cx);
        model.can_discover = can("server.discoverInferenceServers", cx);
        model.engines = std::mem::take(&mut self.model.engines);
        model.hardware = self.model.hardware.take();
        model.refreshing = self.model.refreshing;
        model.dialog_open = self.model.dialog_open;
        model.editing_server = self.model.editing_server.take();
        self.model = model;
        if !self.listed {
            self.listed = true;
            self.list_engines(false, cx);
            self.read_usage(cx);
        }
        cx.notify();
    }

    /// What the gateway recorded of the last day's requests, for the server rows.
    fn read_usage(&mut self, cx: &mut Context<Self>) {
        if !can("server.getInferenceUsage", cx) {
            return;
        }
        live::call(
            cx,
            "server.getInferenceUsage",
            json!({ "window": "24h" }),
            |this: &mut Self, result, cx| {
                // Without an answer the rows leave the lines out, as the web app does.
                this.usage = result.ok();
                cx.notify();
            },
        );
    }

    pub(super) fn list_engines(&mut self, fresh: bool, cx: &mut Context<Self>) {
        self.scanning = true;
        live::call(
            cx,
            "localEngines.list",
            json!({ "fresh": fresh }),
            |this: &mut Self, result, cx| {
                this.scanning = false;
                match result {
                    Ok(value) => {
                        let read = engines_model(&value);
                        this.model.engines = read.engines;
                        this.model.hardware = read.hardware;
                    }
                    Err(error) => this.fail(copy::INSPECT_FAILED, error),
                }
                cx.notify();
            },
        );
    }

    fn fail(&mut self, title: impl Into<SharedString>, detail: impl ToString) {
        self.alert = Some(Notice::error(title, detail));
    }

    fn replace_engine(&mut self, engine: &Value) {
        let read = engines_model(&json!({ "engines": [engine] }));
        for updated in read.engines {
            if let Some(held) = self
                .model
                .engines
                .iter_mut()
                .find(|held| held.kind == updated.kind)
            {
                *held = updated;
            }
        }
    }

    /// Start, stop, restart or update one engine.
    pub(super) fn run_engine(&mut self, kind: &str, action: &str, cx: &mut Context<Self>) {
        if self.live.is_none() || self.busy.is_some() {
            return;
        }
        self.busy = Some(kind.to_owned());
        self.alert = None;
        let update = action == "update";
        let (method, input, title) = if update {
            (
                "localEngines.update",
                json!({ "kind": kind }),
                copy::UPDATE_FAILED.replace("{kind}", kind),
            )
        } else {
            (
                "localEngines.control",
                json!({ "kind": kind, "action": action }),
                copy::CONTROL_FAILED
                    .replace("{action}", action)
                    .replace("{kind}", kind),
            )
        };
        live::call(cx, method, input, move |this: &mut Self, result, cx| {
            this.busy = None;
            match result {
                Ok(value) => {
                    this.alert = value["message"]
                        .as_str()
                        .map(|message| Notice::success(message.to_owned(), ""));
                    if update {
                        this.list_engines(true, cx);
                    } else {
                        this.replace_engine(&value["engine"]);
                    }
                }
                Err(error) => this.fail(title, error),
            }
            cx.notify();
        });
    }

    /// Load, unload, delete or pull one model.
    pub(super) fn manage_model(
        &mut self,
        kind: &str,
        action: &'static str,
        model: String,
        cx: &mut Context<Self>,
    ) {
        if self.live.is_none() || self.busy.is_some() {
            return;
        }
        self.busy = Some(model.clone());
        self.feedback = None;
        live::call(
            cx,
            "localEngines.manageModel",
            json!({ "kind": kind, "action": action, "model": model }),
            |this: &mut Self, result, cx| {
                this.busy = None;
                match result {
                    Ok(value) => {
                        this.feedback = value["message"].as_str().map(str::to_owned);
                        this.replace_engine(&value["engine"]);
                    }
                    Err(error) => this.feedback = Some(error.to_string()),
                }
                cx.notify();
            },
        );
    }

    pub(super) fn save_launch_config(&mut self, kind: &str, config: Value, cx: &mut Context<Self>) {
        if self.live.is_none() {
            return;
        }
        self.alert = None;
        live::call(
            cx,
            "localEngines.saveConfig",
            json!({ "kind": kind, "launchConfig": config }),
            |this: &mut Self, result, cx| {
                match result {
                    Ok(value) => this.replace_engine(&value["engine"]),
                    Err(error) => this.fail(copy::OPTIONS_NOT_SAVED, error),
                }
                cx.notify();
            },
        );
    }

    pub(super) fn read_logs(&mut self, kind: &str, cx: &mut Context<Self>) {
        if self.live.is_none() {
            return;
        }
        let kind = kind.to_owned();
        live::call(
            cx,
            "localEngines.getLogs",
            json!({ "kind": kind, "limit": 200 }),
            move |this: &mut Self, result, cx| {
                // Without an answer the lines the list carried stay.
                if let (Ok(value), Some(Open::Logs(open, lines))) = (result, &mut this.open)
                    && *open == kind
                {
                    *lines = value["lines"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect();
                }
                cx.notify();
            },
        );
    }

    pub(super) fn refresh_servers(&mut self, cx: &mut Context<Self>) {
        self.model.refreshing = true;
        if self.live.is_none() {
            return;
        }
        self.read_usage(cx);
        live::call(
            cx,
            "server.refreshInferenceServers",
            json!({}),
            |this: &mut Self, result, cx| {
                this.model.refreshing = false;
                match result {
                    Ok(value) => {
                        this.snapshots_raw = value["inferenceServers"]
                            .as_array()
                            .cloned()
                            .unwrap_or_default();
                        this.model.snapshots =
                            server_model(&json!({ "inferenceServers": value["inferenceServers"] }))
                                .snapshots;
                    }
                    Err(error) => this.fail(copy::REQUEST_FAILED, error),
                }
                cx.notify();
            },
        );
    }

    /// Sends a model test images. The verdict arrives with the server's next snapshot, so only
    /// a check that could not finish needs words.
    pub(super) fn check_images(&mut self, key: (String, String), cx: &mut Context<Self>) {
        if self.live.is_none() {
            return;
        }
        self.image_notes.remove(&key);
        self.checking_images.insert(key.clone());
        live::call(
            cx,
            "server.checkInferenceModelImages",
            json!({ "serverId": key.0, "model": key.1 }),
            move |this: &mut Self, result, cx| {
                this.checking_images.remove(&key);
                match result {
                    Ok(value) if value["outcome"] == "unknown" => {
                        let detail = value["detail"].as_str().unwrap_or_default().to_owned();
                        this.image_notes.insert(key, detail);
                    }
                    Ok(_) => {}
                    Err(error) => this.fail(copy::REQUEST_FAILED, error),
                }
                cx.notify();
            },
        );
    }

    /// Looks for model servers on the host of a server that does not answer.
    pub(super) fn find_server(&mut self, id: String, address: &str, cx: &mut Context<Self>) {
        self.open = Some(Open::Find(id.clone(), Found::Searching));
        if self.live.is_none() {
            return;
        }
        let host = address
            .split_once("://")
            .map(|(_, rest)| rest.split('/').next().unwrap_or(rest))
            .map(|authority| {
                authority
                    .rsplit_once(':')
                    .map_or(authority, |(host, _)| host)
            });
        let input = host.map_or_else(|| json!({}), |host| json!({ "host": host }));
        live::call(
            cx,
            "server.discoverInferenceServers",
            input,
            move |this: &mut Self, result, cx| {
                if let Some(Open::Find(open, found)) = &mut this.open
                    && *open == id
                {
                    *found = match result {
                        Ok(value) => {
                            Found::Servers(value["servers"].as_array().cloned().unwrap_or_default())
                        }
                        Err(error) => Found::Failed(error.to_string()),
                    };
                }
                cx.notify();
            },
        );
    }

    /// Runs a change of the model and saves the patch it asked for.
    pub(super) fn change(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut InferenceModel, &OnMutation),
    ) {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&asked);
        let collect: OnMutation = Arc::new(move |patch| {
            if let Ok(mut held) = sink.lock() {
                held.extend(
                    patch
                        .iter()
                        .map(|(key, value)| ((*key).to_owned(), value.clone())),
                );
            }
        });
        change(&mut self.model, &collect);
        let patches: Vec<(String, Value)> = asked
            .lock()
            .map(|mut held| std::mem::take(&mut *held))
            .unwrap_or_default();
        for (key, value) in patches {
            (self.on_mutation)(&[(key.as_str(), value.clone())]);
            if key == "inferenceServers" {
                self.save_servers(&value, cx);
            }
        }
    }

    /// Asks the server to read the reference, so a typo shows here and not at the first request.
    pub(super) fn check_secret(&mut self, cx: &mut Context<Self>) {
        let Some(Open::Server(form)) = &mut self.open else {
            return;
        };
        let Some(provider) = form.source.clone() else {
            return;
        };
        let reference = form.reference.read(cx).value().trim().to_owned();
        form.checked = Some(copy::CHECKING_SECRET.to_owned());
        let input = json!({ "source": { "provider": provider, "reference": reference } });
        live::call(
            cx,
            "server.checkSecretSource",
            input,
            |this: &mut Self, result, cx| {
                if let Some(Open::Server(form)) = &mut this.open {
                    form.checked = Some(match result {
                        Ok(value) if value["_tag"] == "Resolved" => {
                            copy::SECRET_RESOLVED.to_owned()
                        }
                        Ok(value) => value["detail"].as_str().unwrap_or_default().to_owned(),
                        Err(_) => copy::UNREACHABLE_CHECK.to_owned(),
                    });
                }
                cx.notify();
            },
        );
    }

    pub(super) fn save_servers(&mut self, patch: &Value, cx: &mut Context<Self>) {
        if self.live.is_none() {
            return;
        }
        let Some(config) = ready_config(cx) else {
            return;
        };
        let mut merged = merged_servers(&config["settings"]["inferenceServers"], patch);
        if let Some(key) = self.key_override.take() {
            // The dialog's patch holds only the server it saved.
            for entry in merged.as_object_mut().into_iter().flatten() {
                if entry.1.is_object() {
                    entry.1["apiKey"] = key.clone();
                }
            }
        }
        self.alert = None;
        update_settings(
            cx,
            json!({ "inferenceServers": merged }),
            |this: &mut Self, result, cx| {
                if let Err(error) = result {
                    this.fail(copy::NOTHING_SAVED, error);
                    this.follow(cx);
                }
                cx.notify();
            },
        );
    }
}
