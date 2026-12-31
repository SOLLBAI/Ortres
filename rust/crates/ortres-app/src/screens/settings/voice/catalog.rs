//! Where speech is transcribed and the speech models of that environment, over `/api/voice`.

use std::time::Duration;

use gpui_kit::*;
use serde_json::{Value, json};

use super::super::connected::Notice;
use super::view::VoiceScreen;
use super::{VoiceModel, copy};
use crate::data::DataError;
use crate::live;
use crate::screens::thread::voice::destination::{self, Destination};
use crate::screens::thread::voice::{DESTINATION, api};

const POLL: Duration = Duration::from_secs(1);

/// What the chosen environment said about its speech models.
#[derive(Default)]
pub(super) struct Catalog {
    environment: String,
    models: Vec<Value>,
    /// `cpu` or `accelerated`: which of a model's timings count here.
    tier: Option<String>,
    hardware: Option<String>,
    unload: Option<String>,
    polling: bool,
}

/// `EnvironmentSpeechModel` as the page's model rows read it.
pub fn row(model: &Value, tier: Option<&str>) -> Value {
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
    // Servers send the timings as one object, or as a number beside the processor's.
    let benchmark = &model["benchmark"];
    let seconds = tier.and_then(|tier| {
        let timings = &benchmark["secondsPer30s"];
        match tier {
            _ if timings.is_object() => timings[tier].as_f64(),
            "accelerated" => timings.as_f64(),
            _ => benchmark["cpuSecondsPer30s"].as_f64(),
        }
    });
    json!({
        "description": model["description"],
        "errorPercent": benchmark["accuracy"]["en"]["errorPercent"],
        "secondsPer30s": seconds,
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

impl VoiceScreen {
    /// Puts the destination and what its environment said into the page's model.
    pub(super) fn with_catalog(&mut self, model: &mut VoiceModel, cx: &mut Context<Self>) {
        let chosen = destination::chosen(cx).unwrap_or(Destination::Off);
        model.cloud_provider = None;
        let environment = match chosen {
            Destination::Off => {
                model.destination = "off".to_owned();
                String::new()
            }
            Destination::Environment(environment) => {
                model.destination = "environment".to_owned();
                environment
            }
            // A provider has no models of the environment's own.
            Destination::Cloud { provider, .. } => {
                model.destination = "cloud".to_owned();
                model.cloud_provider = Some(provider.name().to_owned());
                String::new()
            }
        };
        if self.catalog.environment != environment {
            self.catalog = Catalog {
                environment: environment.clone(),
                ..Catalog::default()
            };
            if !environment.is_empty() {
                self.load_catalog(cx);
            }
        }
        let tier = self.catalog.tier.as_deref();
        let rows: Vec<Value> = self.catalog.models.iter().map(|it| row(it, tier)).collect();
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
            this.catalog.tier = text("benchmarkTier");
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

    pub(super) fn choose_destination(&mut self, value: &Destination, cx: &mut Context<Self>) {
        let choice = [(DESTINATION, value.value())];
        if let Err(error) = live::save_preferences(cx, &choice) {
            self.alert = Some(Notice::error(copy::NOT_SAVED, error));
        }
        self.follow(cx);
        cx.notify();
    }
}
