//! Where speech is transcribed and the speech models of that environment, over `/api/voice`.

use std::time::Duration;

use gpui_kit::*;
use serde_json::{Value, json};

use super::super::connected::Notice;
use super::view::VoiceScreen;
use super::{VoiceModel, copy};
use crate::data::DataError;
use crate::live::{self, Live};
use crate::screens::thread::voice::{DESTINATION, api};

const POLL: Duration = Duration::from_secs(1);

/// What the chosen environment said about its speech models.
#[derive(Default)]
pub(super) struct Catalog {
    environment: String,
    models: Vec<Value>,
    hardware: Option<String>,
    unload: Option<String>,
    polling: bool,
}

/// `EnvironmentSpeechModel` as the page's model rows read it.
pub fn row(model: &Value) -> Value {
    let state = match model["state"].as_str() {
        Some("installed") if model["active"] == true => "selected",
        Some("installed") => "downloaded",
        Some("downloadable") => "missing",
        Some(other) => other,
        None => "missing",
    };
    let badge = if model["recommended"] == true {
        "recommended"
    } else {
        ""
    };
    json!({
        "id": model["id"],
        "name": model["name"],
        "size": model["size"].as_f64().unwrap_or(0.0) as u64,
        "downloaded": model["downloaded"].as_f64().map(|it| it as u64),
        "state": state,
        "badge": badge,
        "languages": model["languages"],
        "streaming": model["supportsStreaming"],
        "translation": model["supportsTranslation"],
    })
}

/// The chosen environment's id, unless voice input is off or nothing was chosen.
fn chosen(cx: &App) -> Option<String> {
    let preferences = Live::get(cx)?.preferences().values();
    let chosen = preferences.get(DESTINATION)?.as_str()?;
    (chosen != "off").then(|| chosen.to_owned())
}

/// The environments that can transcribe, as `(id, name)`.
pub(super) fn environments(cx: &App) -> Vec<(String, String)> {
    let held = Live::get(cx).map(Live::environments).unwrap_or_default();
    held.into_iter()
        .filter(|it| {
            it.config.as_ref().is_some_and(|config| {
                config["environment"]["capabilities"]["voiceTranscription"] == true
            })
        })
        .map(|it| {
            let name = it.label.unwrap_or_else(|| it.id.clone());
            (it.id, name)
        })
        .collect()
}

impl VoiceScreen {
    /// Puts the destination and what its environment said into the page's model.
    pub(super) fn with_catalog(&mut self, model: &mut VoiceModel, cx: &mut Context<Self>) {
        let environment = chosen(cx);
        model.destination = if environment.is_some() {
            "environment".to_owned()
        } else {
            "off".to_owned()
        };
        let environment = environment.unwrap_or_default();
        if self.catalog.environment != environment {
            self.catalog = Catalog {
                environment: environment.clone(),
                ..Catalog::default()
            };
            if !environment.is_empty() {
                self.load_catalog(cx);
            }
        }
        let rows: Vec<Value> = self.catalog.models.iter().map(row).collect();
        model.models = VoiceModel::from_fixture(&json!({ "models": rows })).models;
        if let Some(hardware) = &self.catalog.hardware {
            model.hardware.clone_from(hardware);
        }
        if let Some(unload) = &self.catalog.unload {
            model.unload_timeout.clone_from(unload);
        }
    }

    fn ask_voice(
        &self,
        route: &'static [&'static str],
        body: Option<Value>,
        timeout: Option<Duration>,
        cx: &mut Context<Self>,
        done: impl FnOnce(&mut Self, Result<Value, DataError>, &mut Context<Self>) + 'static,
    ) {
        let environment = self.catalog.environment.clone();
        let asked = environment.clone();
        live::run(
            cx,
            move |data| api::ask(data, asked, route, body, timeout),
            move |this: &mut Self, answer: Result<Value, DataError>, cx| {
                // Another destination was chosen meanwhile.
                if this.catalog.environment == environment {
                    done(this, answer, cx);
                }
            },
        );
    }

    /// Reads the models and, once, what the environment is set to.
    fn load_catalog(&mut self, cx: &mut Context<Self>) {
        self.load_models(cx);
        self.ask_voice(&["status"], None, None, cx, |this, answer, cx| {
            let Ok(status) = answer else {
                return;
            };
            let text = |key: &str| status[key].as_str().map(str::to_owned);
            this.catalog.hardware = text("acceleration");
            this.catalog.unload = text("modelUnloadTimeout");
            this.follow(cx);
        });
    }

    fn load_models(&mut self, cx: &mut Context<Self>) {
        self.ask_voice(&["models"], None, None, cx, |this, answer, cx| {
            match answer {
                Ok(answer) => {
                    this.catalog.models = answer["models"].as_array().cloned().unwrap_or_default();
                }
                Err(error) => this.alert = Some(Notice::error(copy::MODELS_FAILED, error)),
            }
            this.follow(cx);
            this.watch_downloads(cx);
            cx.notify();
        });
    }

    /// Reads the progress every second while a model is on its way.
    fn watch_downloads(&mut self, cx: &mut Context<Self>) {
        let downloading = self
            .catalog
            .models
            .iter()
            .any(|model| matches!(model["state"].as_str(), Some("downloading" | "verifying")));
        if !downloading || self.catalog.polling {
            return;
        }
        self.catalog.polling = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(POLL).await;
            let _ = this.update(cx, |this, cx| {
                this.catalog.polling = false;
                this.load_models(cx);
            });
        })
        .detach();
    }

    /// A change of the chosen environment itself: its models, hardware or unload time.
    pub(super) fn change_environment(
        &mut self,
        route: &'static [&'static str],
        body: Value,
        title: &'static str,
        cx: &mut Context<Self>,
    ) {
        let download = route.last() == Some(&"download");
        let timeout = download.then_some(api::DOWNLOAD_TIMEOUT);
        self.ask_voice(route, Some(body), timeout, cx, move |this, answer, cx| {
            if let Err(error) = answer {
                this.alert = Some(Notice::error(title, error));
            }
            this.load_catalog(cx);
            cx.notify();
        });
        // The download answers only at its end.
        if download {
            cx.spawn(async move |this, cx| {
                cx.background_executor().timer(POLL).await;
                let _ = this.update(cx, |this, cx| this.load_models(cx));
            })
            .detach();
        }
    }

    pub(super) fn choose_destination(&mut self, value: &str, cx: &mut Context<Self>) {
        let choice = [(DESTINATION, json!(value))];
        if let Err(error) = live::save_preferences(cx, &choice) {
            self.alert = Some(Notice::error(copy::NOT_SAVED, error));
        }
        self.follow(cx);
        cx.notify();
    }
}
