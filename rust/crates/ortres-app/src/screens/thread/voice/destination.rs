//! Where this device sends microphone audio (`VoiceTranscriptionDestination`). Nothing is sent
//! before one is chosen.

use gpui_kit::App;
use serde_json::{Value, json};

use super::DESTINATION;
use crate::live::Live;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Provider {
    OpenAi,
    Xai,
    OpenRouter,
}

impl Provider {
    pub const ALL: [Self; 3] = [Self::OpenAi, Self::Xai, Self::OpenRouter];

    /// The name in routes and settings.
    pub fn name(self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::Xai => "xai",
            Self::OpenRouter => "openrouter",
        }
    }

    /// `CLOUD_SPEECH_LABELS`.
    pub fn label(self) -> &'static str {
        match self {
            Self::OpenAi => "OpenAI",
            Self::Xai => "Grok Voice Transcribe",
            Self::OpenRouter => "OpenRouter",
        }
    }

    /// `CLOUD_SPEECH_PROVIDER_NAMES`.
    pub fn company(self) -> &'static str {
        match self {
            Self::Xai => "xAI",
            other => other.label(),
        }
    }

    pub fn of(name: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|provider| provider.name() == name)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Destination {
    Off,
    /// The environment's own speech model.
    Environment(String),
    /// A provider that the environment forwards to. OpenRouter also needs the model.
    Cloud {
        environment: String,
        provider: Provider,
        model: Option<String>,
    },
}

impl Destination {
    /// The preference: `off`, an environment's id, or a cloud grant.
    pub fn read(value: &Value) -> Option<Self> {
        match value {
            Value::String(text) if text == "off" => Some(Self::Off),
            Value::String(id) => Some(Self::Environment(id.clone())),
            Value::Object(_) => Some(Self::Cloud {
                environment: value["environmentId"].as_str()?.to_owned(),
                provider: Provider::of(value["provider"].as_str()?)?,
                model: value["model"].as_str().map(str::to_owned),
            }),
            _ => None,
        }
    }

    pub fn value(&self) -> Value {
        match self {
            Self::Off => json!("off"),
            Self::Environment(id) => json!(id),
            Self::Cloud {
                environment,
                provider,
                model,
            } => {
                let mut value =
                    json!({ "environmentId": environment, "provider": provider.name() });
                if let Some(model) = model {
                    value["model"] = json!(model);
                }
                value
            }
        }
    }

    pub fn environment(&self) -> Option<&str> {
        match self {
            Self::Off => None,
            Self::Environment(environment) | Self::Cloud { environment, .. } => Some(environment),
        }
    }

    /// Whether the environment is there and can do what is asked of it.
    pub fn is_supported(&self, cx: &App) -> bool {
        let needed = match self {
            Self::Off => return false,
            Self::Environment(_) => "voiceTranscription",
            Self::Cloud { .. } => "cloudVoiceTranscription",
        };
        self.environment()
            .is_some_and(|environment| capability(cx, environment, needed))
    }
}

/// What the person chose; `None` while nothing was.
pub fn chosen(cx: &App) -> Option<Destination> {
    Destination::read(Live::get(cx)?.preferences().values().get(DESTINATION)?)
}

pub fn capability(cx: &App, environment: &str, name: &str) -> bool {
    let environments = Live::get(cx).map(Live::environments).unwrap_or_default();
    environments.into_iter().any(|it| {
        it.id == environment
            && it
                .config
                .is_some_and(|config| config["environment"]["capabilities"][name] == true)
    })
}

/// The environments that have the capability, as `(id, name)`.
pub fn environments_with(cx: &App, name: &str) -> Vec<(String, String)> {
    let held = Live::get(cx).map(Live::environments).unwrap_or_default();
    held.into_iter()
        .filter(|it| {
            it.config
                .as_ref()
                .is_some_and(|config| config["environment"]["capabilities"][name] == true)
        })
        .map(|it| {
            let label = it.label.unwrap_or_else(|| it.id.clone());
            (it.id, label)
        })
        .collect()
}
