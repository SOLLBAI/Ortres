//! `server.listTextGeneratorModels` (apps/server/src/ws.ts), over `TextGenerators.listModels`.
//!
//! Node answers when an administrator's policy applies, when the key is a secret reference (only
//! Node's resolver hears of a reload) or not plain ASCII, when Node was told to trust the system's
//! certificates or every one, and for settings or orderings ortresd cannot follow. Without a Node
//! server the certificates are checked here in every case, and every key is read here.

use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use futures::FutureExt as _;
use ortres_protocol::Failure;
use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value, json};

use crate::auth_utils::base64_url_encode;
use crate::methods::{HandBack, hand_back_because};
use crate::secrets::secret_host::SECRETS;
use crate::server_secret_resolver::SecretResolver;
use crate::server_settings::{SECRET_REDACTED, SettingsClient, answer_from_file, get_settings};
use crate::settings_secret_value::{SecretReference, is_secret_reference};
use crate::text_generation::text_generators::{
    GetSettings, ListTextGeneratorModelsInput, TextGenerators, make, sorts_like_node,
};

pub const LIST_TEXT_GENERATOR_MODELS: &str = "server.listTextGeneratorModels";

/// Variables that change which certificates Node's `fetch` trusts, which ortresd does not follow.
const CERTIFICATE_VARIABLES: [&str; 2] = ["NODE_TLS_REJECT_UNAUTHORIZED", "NODE_USE_SYSTEM_CA"];

pub fn is_valid_input(payload: &Value) -> bool {
    let has_text = |input: ListTextGeneratorModelsInput| {
        input
            .config
            .is_none_or(|config| config["apiKey"].is_string())
    };
    parse_input(payload).is_some_and(has_text)
}

fn is_instance_id(id: &str) -> bool {
    id.len() <= 64
        && id.starts_with(|first: char| first.is_ascii_alphabetic())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

/// `TextGeneratorConfig` as its schema decodes it.
fn decode_config(id: &str, config: &Value) -> Option<Value> {
    let mut fields = config.as_object()?.clone();
    let api_key = match fields.remove("apiKey") {
        None => json!(""),
        Some(Value::String(key)) => json!(js_trim(&key)),
        Some(key) => {
            let SecretReference {
                provider,
                reference,
            } = is_secret_reference(&key)?;
            json!({ "provider": provider, "reference": reference })
        }
    };
    // The settings decoder trims, fills defaults and checks the rest as the schema does.
    let mut generators = Map::new();
    generators.insert(id.to_owned(), Value::Object(fields));
    let file = json!({ "projectSettingsFolded": true, "textGenerators": generators });
    let decoded = answer_from_file(&file.to_string(), Path::new(""), SettingsClient::default())?;
    let mut config = decoded.get("textGenerators")?.get(id)?.clone();
    config["apiKey"] = api_key;
    Some(config)
}

/// `ListTextGeneratorModelsInput`, for the payloads answered here. A key the schema does not list
/// goes to Node.
fn parse_input(payload: &Value) -> Option<ListTextGeneratorModelsInput> {
    let mut input = ListTextGeneratorModelsInput::default();
    for (key, value) in payload.as_object()? {
        match key.as_str() {
            "id" => input.id = value.as_str().filter(|id| is_instance_id(id))?.to_owned(),
            "config" => {}
            "refresh" => input.refresh = Some(value.as_bool()?),
            "test" => input.test = Some(value.as_bool()?),
            "model" => {
                let model = js_trim(value.as_str()?);
                if model.is_empty() {
                    return None;
                }
                input.model = Some(model.to_owned());
            }
            _ => return None,
        }
    }
    if input.id.is_empty() {
        return None;
    }
    if let Some(config) = payload.get("config") {
        input.config = Some(decode_config(&input.id, config)?);
    }
    Some(input)
}

/// `ServerSettingsService.getSettings`: `settings.json` with each text generator's saved key read
/// from the secret store. `None` is settings only Node can read.
fn saved_settings(path: &Path, secrets_dir: &Path) -> Option<Value> {
    let client = SettingsClient {
        secret_references: true,
        http_usage_limit_sources: true,
    };
    let mut settings = get_settings(path, false, client)?;
    let generators = settings.get_mut("textGenerators");
    for (id, generator) in generators
        .and_then(Value::as_object_mut)
        .into_iter()
        .flatten()
    {
        if generator.get("apiKey").and_then(Value::as_str) != Some(SECRET_REDACTED) {
            continue;
        }
        let name = format!(
            "text-generator-{}-{}.bin",
            base64_url_encode(id),
            base64_url_encode("apiKey")
        );
        let bytes = std::fs::read(secrets_dir.join(name)).ok()?;
        // `TextDecoder` drops a leading byte order mark.
        let text = String::from_utf8_lossy(&bytes);
        generator["apiKey"] = json!(text.strip_prefix('\u{feff}').unwrap_or(&text));
    }
    Some(settings)
}

/// Whether this key goes into a request header the same way from ortresd as from Node.
fn is_plain_key(config: &Value) -> bool {
    config
        .get("apiKey")
        .and_then(Value::as_str)
        .is_some_and(|key| {
            key == SECRET_REDACTED || key.bytes().all(|byte| matches!(byte, b' '..=b'~'))
        })
}

fn trusts_like_node(variable: impl Fn(&str) -> Option<String>) -> bool {
    let set = |name: &&str| variable(name).is_some_and(|value| !value.is_empty());
    !CERTIFICATE_VARIABLES.iter().any(set)
        && !variable("NODE_OPTIONS")
            .is_some_and(|options| options.contains("-ca") || options.contains("openssl"))
}

pub struct ServerListTextGeneratorModels {
    text_generators: TextGenerators,
    get_settings: GetSettings,
    /// Whether no administrator's policy applies and Node would trust the same certificates.
    answers: bool,
    is_alone: bool,
}

impl ServerListTextGeneratorModels {
    pub fn new(
        settings_path: PathBuf,
        secrets_dir: PathBuf,
        managed_policy: bool,
        is_alone: bool,
        secrets: SecretResolver,
        variable: impl Fn(&str) -> Option<String>,
    ) -> Self {
        let get_settings: GetSettings = Arc::new(move || {
            let (path, secrets_dir) = (settings_path.clone(), secrets_dir.clone());
            tokio::task::spawn_blocking(move || saved_settings(&path, &secrets_dir))
                .map(|read| read.ok().flatten())
                .boxed()
        });
        Self {
            text_generators: make(Arc::clone(&get_settings), None, secrets),
            get_settings,
            answers: !managed_policy && (is_alone || trusts_like_node(variable)),
            is_alone,
        }
    }

    pub async fn handle(&self, payload: &Value) -> Result<Value, Failure> {
        let unsupported = || hand_back_because(HandBack::Unsupported);
        if !self.answers {
            return Err(unsupported());
        }
        let input = parse_input(payload).ok_or_else(|| hand_back_because(HandBack::Gate))?;
        if !ortres_fs::collation::ported() {
            return Err(hand_back_because(HandBack::Locale));
        }
        // Decided before anything is sent: the saved key may be the one that goes out.
        let settings = (self.get_settings)().await.ok_or_else(unsupported)?;
        let saved = settings
            .get("textGenerators")
            .and_then(|all| all.get(&input.id));
        let mut configs = input.config.iter().chain(saved);
        if !self.is_alone && !configs.all(is_plain_key) {
            return Err(unsupported());
        }
        match self.text_generators.list_models(input).await {
            Ok(listed) => {
                if !sorts_like_node(&listed.models) {
                    return Err(hand_back_because(HandBack::Locale));
                }
                serde_json::to_value(listed).map_err(|_| unsupported())
            }
            Err(error) => Err(match serde_json::to_value(error) {
                Ok(error) => Failure::Fail(error),
                Err(_) => unsupported(),
            }),
        }
    }
}

/// The one service of this server, whose model lists every connection shares. `is_alone` is whether
/// there is no Node server to hand back to.
pub fn service(
    settings_path: &Path,
    secrets_dir: &Path,
    managed_policy: bool,
    is_alone: bool,
) -> &'static ServerListTextGeneratorModels {
    static SERVICE: OnceLock<ServerListTextGeneratorModels> = OnceLock::new();
    SERVICE.get_or_init(|| {
        let secrets = SECRETS.get().filter(|_| is_alone);
        let secrets = secrets.map(|secrets| (*secrets.resolver()).clone());
        // With Node no reference gets this far.
        let secrets = secrets
            .unwrap_or_else(|| crate::server_secret_resolver::make(Vec::new(), Default::default));
        ServerListTextGeneratorModels::new(
            settings_path.to_path_buf(),
            secrets_dir.to_path_buf(),
            managed_policy,
            is_alone,
            secrets,
            |name| std::env::var(name).ok(),
        )
    })
}

#[cfg(test)]
#[path = "server_list_text_generator_models_tests.rs"]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests;
