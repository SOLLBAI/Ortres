//! The page in the running app: this device's preferences, the server's settings for the
//! shared dictionary and the cleanup model, and the speech models of the chosen environment.

use std::sync::{Arc, Mutex};

use gpui_kit::*;
use serde_json::{Map, Value, json};

use super::super::connected::{Notice, ServerState, holds_scope, ready_config, update_settings};
use super::view::VoiceScreen;
use super::{LANGUAGE_NAMES, OnMutation, VoiceModel, copy};
use crate::data::SETTINGS_WRITE;
use crate::live::{self, Live};
use crate::screens::thread::voice::{mic, order};
use crate::theme::Theme;

/// The keys of a patch that belong to the server; the rest stay on this device.
const SERVER_KEYS: [&str; 2] = [
    "speechProjectCustomWords",
    "speechPostProcessingModelSelection",
];

/// Consent to send transcripts to a model, kept on this device as the web app keeps it.
const CLEANUP_GRANT: &str = "voiceCleanupGranted";

/// The model for what this device and the server hold.
pub fn stored_model(preferences: &Value, server: &Value) -> VoiceModel {
    let mut settings: Map<String, Value> = preferences.as_object().cloned().unwrap_or_default();
    for key in SERVER_KEYS {
        settings.insert(key.to_owned(), server[key].clone());
    }
    let microphones: Vec<Value> = settings
        .get("voiceMicrophones")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter(|entry| entry["deviceId"].is_string())
        .map(|entry| json!({ "id": entry["deviceId"], "label": entry["label"] }))
        .collect();
    let languages: Vec<&str> = LANGUAGE_NAMES.iter().map(|(code, _)| *code).collect();
    VoiceModel::from_fixture(&json!({
        "cleanupGranted": preferences[CLEANUP_GRANT],
        "settings": settings,
        "microphones": microphones,
        "languages": languages,
    }))
}

/// Splits a patch into what this device keeps and what the server does.
pub fn split_patch(patch: &Value) -> (Vec<(&str, Value)>, Map<String, Value>) {
    let mut device = Vec::new();
    let mut server = Map::new();
    for (key, value) in patch.as_object().into_iter().flatten() {
        if SERVER_KEYS.contains(&key.as_str()) {
            server.insert(key.clone(), value.clone());
        } else {
            device.push((key.as_str(), value.clone()));
        }
    }
    (device, server)
}

impl VoiceScreen {
    pub fn live(theme: Theme, cx: &mut Context<Self>) -> Self {
        let mut screen = Self::new(theme, VoiceModel::default(), Arc::new(|_| {}));
        screen.live = Some(cx.observe_global::<Live>(Self::follow));
        screen.follow(cx);
        screen.refresh_microphones(cx);
        screen
    }

    /// Lists the connected microphones and adds the new ones to the saved order.
    pub(super) fn refresh_microphones(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            let devices = cx.background_spawn(async { mic::list() }).await;
            let _ = this.update(cx, |this, cx| {
                let preferences = Live::get(cx).map(|live| live.preferences().values().clone());
                let mut saved = order::read(&preferences.unwrap_or_default());
                this.devices = devices;
                if order::remember(&mut saved, &this.devices) {
                    let changes = [("voiceMicrophones", order::value(&saved))];
                    if let Err(error) = live::save_preferences(cx, &changes) {
                        this.alert = Some(Notice::error(copy::NOT_SAVED, error));
                    }
                }
                this.follow(cx);
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn follow(&mut self, cx: &mut Context<Self>) {
        let ready = ServerState::read(cx) == ServerState::Ready;
        let config = ready_config(cx).filter(|_| ready);
        self.server_ready = config.is_some() && holds_scope(SETTINGS_WRITE, cx);
        let preferences = Live::get(cx)
            .map(|live| live.preferences().values().clone())
            .unwrap_or_default();
        let mut model = stored_model(
            &preferences,
            config
                .as_ref()
                .map_or(&Value::Null, |config| &config["settings"]),
        );
        model.advanced_open = self.model.advanced_open;
        for microphone in &mut model.microphones {
            microphone.connected = self.devices.iter().any(|(id, _)| *id == microphone.id);
        }
        self.with_catalog(&mut model, cx);
        let selection = config.as_ref().map_or(Value::Null, |config| {
            config["settings"]["speechPostProcessingModelSelection"].clone()
        });
        if model != self.model || selection != self.cleanup_selection {
            self.cleanup_selection = selection;
            self.model = model;
            cx.notify();
        }
    }

    /// Runs a change of the model and saves the patch it asked for.
    pub(super) fn change(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut VoiceModel, &OnMutation),
    ) {
        let asked = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&asked);
        let collect: OnMutation = Arc::new(move |mutation: &Value| {
            if let Ok(mut held) = sink.lock() {
                held.push(mutation.clone());
            }
        });
        change(&mut self.model, &collect);
        let mutations = asked
            .lock()
            .map(|mut held| std::mem::take(&mut *held))
            .unwrap_or_default();
        for mutation in mutations {
            (self.on_mutation)(&mutation);
            if self.live.is_some() {
                let body = json!({ "modelId": mutation["id"] });
                match mutation["type"].as_str() {
                    Some("speechModelDownload") => {
                        let title = copy::DOWNLOAD_MODEL_FAILED;
                        self.change_environment(&["models", "download"], body, title, cx);
                    }
                    Some("speechModelCancelDownload") => {
                        let title = copy::CANCEL_FAILED;
                        self.change_environment(&["models", "cancel"], body, title, cx);
                    }
                    Some("speechModelDelete") => {
                        let title = copy::DELETE_FAILED;
                        self.change_environment(&["models", "remove"], body, title, cx);
                    }
                    _ => {}
                }
            }
            if self.live.is_some() && mutation["type"] == "updateSettings" {
                self.save(&mutation["patch"], cx);
            }
            if self.live.is_some() && mutation["type"] == "chooseTranscriptCleanup" {
                let grant = [(CLEANUP_GRANT, mutation["enabled"].clone())];
                if let Err(error) = live::save_preferences(cx, &grant) {
                    self.alert = Some(Notice::error(copy::NOT_SAVED, error));
                }
            }
        }
        cx.notify();
    }

    pub(super) fn save(&mut self, patch: &Value, cx: &mut Context<Self>) {
        self.alert = None;
        // These belong to the environment that transcribes.
        if let Some(id) = patch.get("speechModelId") {
            let body = json!({ "modelId": id });
            let title = copy::SELECT_MODEL_FAILED;
            return self.change_environment(&["models", "select"], body, title, cx);
        }
        if let Some(value) = patch.get("speechAcceleration") {
            let body = json!({ "acceleration": value });
            let title = copy::HARDWARE_FAILED;
            return self.change_environment(&["acceleration"], body, title, cx);
        }
        if let Some(value) = patch.get("speechModelUnloadTimeout") {
            let body = json!({ "timeout": value });
            let title = copy::UNLOAD_FAILED;
            return self.change_environment(&["model-unload-timeout"], body, title, cx);
        }
        let (device, server) = split_patch(patch);
        if !device.is_empty()
            && let Err(error) = live::save_preferences(cx, &device)
        {
            self.alert = Some(Notice::error(copy::NOT_SAVED, error));
        }
        if !server.is_empty() {
            update_settings(cx, Value::Object(server), |this: &mut Self, result, cx| {
                if let Err(error) = result {
                    this.alert = Some(Notice::error(copy::NOT_SAVED, error));
                    this.follow(cx);
                }
                cx.notify();
            });
        }
    }
}
