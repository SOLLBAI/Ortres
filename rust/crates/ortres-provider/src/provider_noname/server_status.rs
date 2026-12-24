#![allow(dead_code)]

//! Port of `packages/provider-noname/src/server/status.ts`.

use std::sync::Arc;

use serde_json::{Map, Value, json};

use super::server_api::no_name_model_choices;
use super::server_bridge::{NONAME_DEFAULT_MODEL, NoNameClient};
use super::settings::{NoNameSettings, no_name_server_url};
use crate::provider_core::server_snapshot_probe::{
    BuildServerProviderInput, ProviderProbeResult, ServerProviderPresentation, Sleep,
    build_server_provider, provider_models_from_settings, timeout_option,
};

pub const NONAME_DRIVER_KIND: &str = "noname";
/// NoName asks before writes and commands; Full access answers those asks itself.
const NONAME_SUPPORTED_RUNTIME_MODES: [&str; 2] = ["approval-required", "full-access"];
const PROBE_TIMEOUT_MS: u64 = 5_000;

/// `makeNoNameClient(url)`, whose HTTP client has no Rust port.
pub type MakeNoNameClient = Arc<dyn Fn(&str) -> Arc<dyn NoNameClient> + Send + Sync>;

/// What the probes of a NoName server read from their services.
#[derive(Clone)]
pub struct NoNameProbeServices {
    pub make_no_name_client: MakeNoNameClient,
    pub sleep: Sleep,
}

/// `EMPTY_CAPABILITIES`.
fn empty_capabilities() -> Value {
    json!({ "optionDescriptors": [] })
}

/// `DEFAULT_MODEL`.
fn default_model() -> Value {
    json!({
        "slug": NONAME_DEFAULT_MODEL,
        "name": "NoName default",
        "isCustom": false,
        "capabilities": empty_capabilities(),
    })
}

fn snapshot(
    settings: &NoNameSettings,
    checked_at: &str,
    installed: bool,
    status: &'static str,
    message: Option<String>,
    listed: Vec<Value>,
) -> Map<String, Value> {
    build_server_provider(BuildServerProviderInput {
        driver: Some(NONAME_DRIVER_KIND),
        presentation: ServerProviderPresentation {
            display_name: "NoName",
            show_interaction_mode_toggle: Some(false),
            supported_runtime_modes: Some(NONAME_SUPPORTED_RUNTIME_MODES.to_vec()),
            ..ServerProviderPresentation::default()
        },
        enabled: settings.enabled,
        checked_at,
        models: provider_models_from_settings(
            listed,
            &settings.custom_models,
            &empty_capabilities(),
        ),
        slash_commands: Vec::new(),
        probe: ProviderProbeResult {
            installed,
            version: None,
            status,
            auth: json!({ "status": "unknown" }),
            message,
            usage_limits: None,
        },
    })
}

/// `buildInitialNoNameProviderSnapshot`; `checked_at` is `DateTime.now`.
pub fn build_initial_no_name_provider_snapshot(
    settings: &NoNameSettings,
    checked_at: &str,
) -> Map<String, Value> {
    let message = if settings.enabled {
        "Looking for NoName..."
    } else {
        "NoName is disabled in Ortres settings."
    };
    snapshot(
        settings,
        checked_at,
        false,
        "warning",
        Some(message.to_owned()),
        vec![default_model()],
    )
}

/// `checkNoNameProviderStatus`; `checked_at` is `DateTime.now`.
pub async fn check_no_name_provider_status(
    services: &NoNameProbeServices,
    settings: &NoNameSettings,
    checked_at: &str,
) -> Map<String, Value> {
    if !settings.enabled {
        return build_initial_no_name_provider_snapshot(settings, checked_at);
    }
    let url = no_name_server_url(settings);
    let probed = timeout_option(&services.sleep, PROBE_TIMEOUT_MS, async {
        let client = (services.make_no_name_client)(&url);
        client.health().await?;
        client.models().await
    })
    .await;
    let Some(Ok(models)) = probed else {
        let message =
            format!("NoName is not answering at {url}. Start it there, or change its address.");
        return snapshot(
            settings,
            checked_at,
            false,
            "error",
            Some(message),
            vec![default_model()],
        );
    };
    let mut default_model = default_model();
    default_model["isDefault"] = json!(true);
    let mut listed = vec![default_model];
    listed.extend(no_name_model_choices(&models).into_iter().map(|choice| {
        json!({
            "slug": choice.value,
            "name": choice.name,
            "isCustom": false,
            "capabilities": empty_capabilities(),
        })
    }));
    snapshot(settings, checked_at, true, "ready", None, listed)
}

/// Whether a NoName server answers at the default address, for switching NoName on where it runs.
pub async fn no_name_server_answers(services: &NoNameProbeServices) -> bool {
    let url = no_name_server_url(&NoNameSettings::default());
    let answered = timeout_option(&services.sleep, PROBE_TIMEOUT_MS, async {
        (services.make_no_name_client)(&url).health().await
    })
    .await;
    matches!(answered, Some(Ok(_)))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::super::status_test_support::{FakeNoName, probe_services};
    use super::*;
    use crate::provider_core::server_driver_snapshot_test_support::CHECKED_AT;

    fn enabled(server_url: &str) -> NoNameSettings {
        NoNameSettings {
            enabled: true,
            server_url: server_url.to_owned(),
            custom_models: Vec::new(),
        }
    }

    async fn check(server: FakeNoName, settings: &NoNameSettings) -> (Value, Vec<String>) {
        let (services, urls) = probe_services(server);
        let snapshot = check_no_name_provider_status(&services, settings, CHECKED_AT).await;
        let urls = urls.lock().unwrap().clone();
        (Value::Object(snapshot), urls)
    }

    #[test]
    fn looks_for_no_name_until_the_first_check() {
        let looking = build_initial_no_name_provider_snapshot(&enabled(""), CHECKED_AT);
        assert_eq!(looking["installed"], false);
        assert_eq!(looking["status"], "warning");
        assert_eq!(looking["message"], "Looking for NoName...");
        assert_eq!(looking["showInteractionModeToggle"], false);
        assert_eq!(
            looking["supportedRuntimeModes"],
            json!(["approval-required", "full-access"])
        );
        assert_eq!(looking["models"], json!([default_model()]));
    }

    #[tokio::test]
    async fn never_calls_a_disabled_server() {
        let settings = NoNameSettings::default();
        let (snapshot, urls) = check(FakeNoName::default(), &settings).await;
        assert_eq!(snapshot["status"], "disabled");
        assert_eq!(snapshot["installed"], false);
        assert_eq!(
            snapshot["message"],
            "NoName is disabled in Ortres settings."
        );
        assert_eq!(urls, Vec::<String>::new());
    }

    #[tokio::test]
    async fn lists_no_names_default_and_its_providers_models() {
        let server = FakeNoName {
            models: json!({ "providers": [
                { "id": "local", "name": "Local", "models": ["a", "b"] },
                { "id": "off", "models": ["c"], "off": true },
            ] }),
            ..FakeNoName::default()
        };
        let settings = NoNameSettings {
            custom_models: vec![json!("local/mine")],
            ..enabled("http://10.0.0.5:9000/")
        };
        let (snapshot, urls) = check(server, &settings).await;
        assert_eq!(urls, ["http://10.0.0.5:9000"]);
        assert_eq!(snapshot["status"], "ready");
        assert_eq!(snapshot["installed"], true);
        assert_eq!(snapshot["version"], Value::Null);
        assert_eq!(snapshot.get("message"), None);
        let models: Vec<Value> = snapshot["models"]
            .as_array()
            .unwrap()
            .iter()
            .map(|model| {
                json!([
                    model["slug"],
                    model["name"],
                    model["isDefault"] == true,
                    model["isCustom"]
                ])
            })
            .collect();
        assert_eq!(
            models,
            [
                json!(["default", "NoName default", true, false]),
                json!(["local/a", "a · Local", false, false]),
                json!(["local/b", "b · Local", false, false]),
                json!(["local/mine", "local/mine", false, true]),
            ]
        );
    }

    #[tokio::test]
    async fn names_the_address_of_a_server_that_does_not_answer() {
        for server in [
            FakeNoName {
                healthy: false,
                ..FakeNoName::default()
            },
            FakeNoName {
                models: Value::Null,
                ..FakeNoName::default()
            },
            FakeNoName {
                hangs: true,
                ..FakeNoName::default()
            },
        ] {
            let (snapshot, _) = check(server, &enabled("")).await;
            assert_eq!(snapshot["status"], "error");
            assert_eq!(snapshot["installed"], false);
            assert_eq!(
                snapshot["message"],
                "NoName is not answering at http://127.0.0.1:8890. Start it there, or change its address."
            );
            assert_eq!(snapshot["models"], json!([default_model()]));
        }
    }

    #[tokio::test]
    async fn answers_for_the_default_address() {
        for (server, answers) in [
            (
                FakeNoName {
                    models: Value::Null,
                    ..FakeNoName::default()
                },
                true,
            ),
            (
                FakeNoName {
                    healthy: false,
                    ..FakeNoName::default()
                },
                false,
            ),
            (
                FakeNoName {
                    hangs: true,
                    ..FakeNoName::default()
                },
                false,
            ),
        ] {
            let (services, urls) = probe_services(server);
            assert_eq!(no_name_server_answers(&services).await, answers);
            assert_eq!(*urls.lock().unwrap(), ["http://127.0.0.1:8890"]);
        }
    }
}
