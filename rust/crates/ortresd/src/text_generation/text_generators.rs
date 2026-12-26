#![allow(dead_code)]

//! Port of `apps/server/src/textGeneration/TextGenerators.ts`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use futures::future::{BoxFuture, ready};
use ortres_provider::provider_core::server_text_generation_operations::{
    Request, Runner, decode_json_reply, without_investigation,
};
use ortres_provider::provider_core::server_text_generation_utils::TextGenerationError;
use ortres_shared::server_settings::text_generator_for_selection;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::text_generator_drivers::{
    TEXT_GENERATOR_DRIVERS, TextGeneratorConnection, TextGeneratorDriver, TextGeneratorRequestError,
};
use crate::inference::inference_server_registry::url_host;
use crate::secrets::secret_resolver::settings_secret_value;
use crate::server_secret_resolver::SecretResolver;
use crate::server_settings::SECRET_REDACTED;
use crate::settings_secret_value::require_settings_secret;

/// `ServerSettingsService.getSettings`: the decoded settings with their saved secrets, not
/// redacted ones. `None` is a failed read.
pub type GetSettings = Arc<dyn Fn() -> BoxFuture<'static, Option<Value>> + Send + Sync>;

/// `ListTextGeneratorModelsInput` (`packages/contracts`).
#[derive(Clone, Default, Deserialize)]
pub struct ListTextGeneratorModelsInput {
    pub id: String,
    /// Unsaved settings to check before saving. A redacted key keeps the one saved under `id`.
    #[serde(default)]
    pub config: Option<Value>,
    /// Skip the server's cached list and ask the API again.
    #[serde(default)]
    pub refresh: Option<bool>,
    /// Also have a model answer a tiny prompt, which proves the key, endpoint, and model.
    #[serde(default)]
    pub test: Option<bool>,
    /// With `test`, the model to try; a cheap listed one when omitted.
    #[serde(default)]
    pub model: Option<String>,
}

/// `ListTextGeneratorModelsResult` (`packages/contracts`).
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ListTextGeneratorModelsResult {
    pub models: Vec<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tested_model: Option<String>,
}

/// Whether ortresd orders these models as Node's locale does.
pub fn sorts_like_node(models: &[Value]) -> bool {
    models
        .iter()
        .all(|model| ortres_fs::collation::ascii_sortable(text(model, "id")))
}

/// `TextGeneratorError` (`packages/contracts`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "_tag")]
pub struct TextGeneratorError {
    pub detail: String,
}

struct CachedModels {
    config: Value,
    models: Vec<Value>,
}

fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or_default()
}

fn request_error(detail: impl Into<String>) -> TextGeneratorRequestError {
    TextGeneratorRequestError {
        detail: detail.into(),
        cause: None,
    }
}

/// The generator's name for messages: its label, else the host it reaches.
fn generator_label(config: &Value) -> String {
    match text(config, "label") {
        "" => match reqwest::Url::parse(text(config, "baseUrl")) {
            Ok(url) => url_host(&url),
            Err(_) => "The model API".to_owned(),
        },
        label => label.to_owned(),
    }
}

fn driver_of(config: &Value) -> Result<TextGeneratorDriver, TextGeneratorRequestError> {
    // The settings schema admits only the kinds that have a driver.
    let kind = text(config, "kind");
    let driver = TEXT_GENERATOR_DRIVERS.get(kind).copied();
    driver.ok_or_else(|| request_error(format!("Unknown text generator kind: {kind}")))
}

/// `TextGenerators`: the text generators configured in settings, which are model APIs that
/// generate text but cannot run agents.
pub struct TextGenerators {
    get_settings: GetSettings,
    secrets: SecretResolver,
    model_cache: Mutex<HashMap<String, CachedModels>>,
    /// Settings already drop saved generators under an allow-list; this stops unsaved ones too.
    allow_listed: bool,
}

/// `make`. `managed_policy` is `ServerSettingsService.managedPolicy`.
pub fn make(
    get_settings: GetSettings,
    managed_policy: Option<&Value>,
    secrets: SecretResolver,
) -> TextGenerators {
    TextGenerators {
        get_settings,
        secrets,
        model_cache: Mutex::default(),
        allow_listed: managed_policy
            .is_some_and(|policy| policy.pointer("/limits/providers/allowedDrivers").is_some()),
    }
}

async fn connect(
    secrets: &SecretResolver,
    config: &Value,
) -> Result<TextGeneratorConnection, TextGeneratorRequestError> {
    let api_key = settings_secret_value(config.get("apiKey"));
    let api_key = require_settings_secret(secrets, api_key).await;
    Ok(TextGeneratorConnection {
        base_url: text(config, "baseUrl").to_owned(),
        api_key: api_key.map_err(|cause| request_error(cause.message()))?,
        label: generator_label(config),
    })
}

fn runner_for(secrets: SecretResolver, config: Value) -> Runner {
    Arc::new(move |request: Request| {
        let (secrets, config) = (secrets.clone(), config.clone());
        Box::pin(async move {
            let generated = async {
                let driver = driver_of(&config)?;
                let connection = connect(&secrets, &config).await?;
                let model = &request.model_selection.model;
                (driver.generate)(&connection, model, &request.prompt).await
            };
            let reply = generated.await.map_err(|error| TextGenerationError {
                operation: request.operation.as_str().to_owned(),
                detail: error.detail.clone(),
                cause: Some(error.detail),
            })?;
            decode_json_reply(
                request.operation,
                &request.output_schema,
                &generator_label(&config),
                &reply,
            )
        })
    })
}

impl TextGenerators {
    async fn read_config(&self, id: &str) -> Result<Option<Value>, TextGeneratorRequestError> {
        let settings = (self.get_settings)()
            .await
            .ok_or_else(|| request_error("Couldn't read this environment's settings."))?;
        let settings = settings.as_object();
        Ok(settings.and_then(|settings| text_generator_for_selection(settings, id).cloned()))
    }

    /// The runner for a text generator id, or `None` when the id names no text generator.
    pub async fn runner(&self, id: &str) -> Option<Runner> {
        let config = self.read_config(id).await.ok().flatten()?;
        let label = generator_label(&config);
        if config.get("enabled") == Some(&json!(false)) {
            let detail = format!("{label} is off. Turn it on in Settings → Providers.");
            return Some(Arc::new(move |request: Request| {
                Box::pin(ready(Err(TextGenerationError {
                    operation: request.operation.as_str().to_owned(),
                    detail: detail.clone(),
                    cause: None,
                })))
            }));
        }
        let run = runner_for(self.secrets.clone(), config);
        Some(without_investigation(&label, run))
    }

    /// Models that do not `sorts_like_node` come back untested: Node answers for them, and would
    /// send the test again.
    pub async fn list_models(
        &self,
        input: ListTextGeneratorModelsInput,
    ) -> Result<ListTextGeneratorModelsResult, TextGeneratorError> {
        let listed = self.read_models(input).await;
        listed.map_err(|error| TextGeneratorError {
            detail: error.detail,
        })
    }

    async fn read_models(
        &self,
        input: ListTextGeneratorModelsInput,
    ) -> Result<ListTextGeneratorModelsResult, TextGeneratorRequestError> {
        if self.allow_listed {
            return Err(request_error(
                "Your organization's provider policy turns off text generators.",
            ));
        }
        // Checking unsaved settings, or testing, must reach the API rather than trust the cache.
        let test = input.test == Some(true);
        let fresh = input.config.is_some() || test;
        let saved = self.read_config(&input.id).await?;
        let config = match input.config {
            None => saved,
            Some(mut config) => {
                if text(&config, "apiKey") == SECRET_REDACTED {
                    // The saved key goes only to the endpoint it was saved for.
                    let saved = saved.filter(|saved| saved.get("baseUrl") == config.get("baseUrl"));
                    let api_key = saved.and_then(|saved| saved.get("apiKey").cloned());
                    config["apiKey"] = api_key.unwrap_or_else(|| json!(""));
                }
                Some(config)
            }
        };
        let config =
            config.ok_or_else(|| request_error("That text generator no longer exists."))?;
        if !fresh && input.refresh != Some(true) {
            let cache = self.lock_cache();
            // Keyed on the whole config so a changed URL or key never serves another API's list.
            let cached = cache
                .get(&input.id)
                .filter(|cached| cached.config == config);
            if let Some(cached) = cached {
                return Ok(ListTextGeneratorModelsResult {
                    models: cached.models.clone(),
                    tested_model: None,
                });
            }
        }
        let connection = connect(&self.secrets, &config).await?;
        let driver = driver_of(&config)?;
        let models = (driver.list_models)(&connection).await?;
        if test && sorts_like_node(&models) {
            // An explicit test sends one tiny request: some APIs list models without checking the
            // key.
            let is_cheap = |model: &&Value| {
                let id = text(model, "id").to_ascii_lowercase();
                ["haiku", "mini", "flash", "nano"]
                    .iter()
                    .any(|name| id.contains(name))
            };
            let cheap = models.iter().find(is_cheap).or(models.first());
            let model = input
                .model
                .or_else(|| cheap.map(|model| text(model, "id").to_owned()));
            let Some(model) = model else {
                let label = &connection.label;
                return Err(request_error(format!(
                    "{label} lists no models to test with."
                )));
            };
            (driver.generate)(&connection, &model, "Reply with OK.").await?;
            return Ok(ListTextGeneratorModelsResult {
                models,
                tested_model: Some(model),
            });
        }
        let cached = CachedModels {
            config,
            models: models.clone(),
        };
        self.lock_cache().insert(input.id, cached);
        Ok(ListTextGeneratorModelsResult {
            models,
            tested_model: None,
        })
    }

    fn lock_cache(&self) -> std::sync::MutexGuard<'_, HashMap<String, CachedModels>> {
        self.model_cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
#[path = "text_generators_tests.rs"]
mod text_generators_tests;
