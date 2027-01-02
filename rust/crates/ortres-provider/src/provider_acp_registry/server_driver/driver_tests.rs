//! Port of `packages/provider-acp-registry/src/server/driver.test.ts` and
//! `clineThinking.test.ts`.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#![allow(clippy::result_large_err)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use futures::future::{BoxFuture, ready};
use futures::stream::BoxStream;
use futures::{FutureExt, StreamExt};
use pretty_assertions::assert_eq;
use serde_json::{Value, json};

use super::*;
use crate::acp_connection::tests::within;
use crate::provider_acp_registry::server_acp_registry_runtime_coordinator::{
    AcpRegistryRuntimeCoordinator, make as make_coordinator,
};
use crate::provider_acp_registry::server_acp_registry_support::AcpRegistryError;
use crate::provider_acp_registry::server_acp_registry_support::paths::AcpRegistryInspection;
use crate::provider_acp_registry::server_acp_registry_support::with_cline_thinking::{
    AcpSpawnInput, ResolvedAcpRegistryAgent,
};
use crate::provider_acp_registry::server_adapter::acp_registry_adapter::{
    CLINE_THINKING_OPTION_ID, KiloAcp, cline_thinking_for_selection,
};
use crate::provider_acp_registry::server_auth::AcpRegistryAuthCatalog;
use crate::provider_acp_registry::server_kilo_serve::KiloServeEnv;
use crate::provider_acp_registry::server_probe::acp_registry_probe_result::{
    AcpRegistryCatalog, AcpRegistryConfigurationProbe, AcpRegistryConfigurationProbeInput,
    AcpRegistryConfigurationProbeResult, AcpRegistryOperationError, AcpRegistryProbeResult,
    AcpRegistrySessionManagement, AcpSessionRuntimeStartResult, acp_registry_probe_result,
};
use crate::provider_acp_registry::server_probe::{
    AcpRegistryLiveConfiguration, AcpRegistryProbeAuthMethod, AcpRegistryProbeModel,
    AcpRegistrySkill, AcpRegistrySlashCommand, acp_registry_advertises_model_catalog,
    normalize_acp_registry_live_configuration,
};
use crate::provider_acp_registry::server_runtime_factories::AcpRegistryRuntimes;
use crate::provider_core::server_driver_snapshot_test_support::{
    acp_services, create_input, recording_spawner, snapshot_services,
};
use crate::provider_core::server_snapshot::{ManagedServerProvider, ServerProvider};
use crate::provider_opencode::server_driver::tests::Setup;
use crate::provider_options::{ModelSelection, ProviderOptionDescriptor};
use crate::server_acp_session_runtime::runtime::tests::host;
use crate::settings::AcpRegistrySettings;

const CHECKED_AT: &str = "2026-08-13T10:00:00.000Z";
const INSTANCE: &str = "acpRegistry_test";

fn identity() -> SnapshotIdentity {
    SnapshotIdentity {
        instance_id: INSTANCE.to_owned(),
        display_name: Some("Test ACP".to_owned()),
        accent_color: None,
        continuation_key: "acpRegistry:instance:acpRegistry_test".to_owned(),
    }
}

fn settings(value: Value) -> AcpRegistrySettings {
    serde_json::from_value(value).expect("settings")
}

fn ready_inspection(version: Option<&str>, distribution: &str) -> AcpRegistryInspection {
    AcpRegistryInspection::Ready {
        agent_id: "test-agent".to_owned(),
        version: version.map(str::to_owned),
        distribution: distribution.to_owned(),
        documentation_url: None,
    }
}

fn model(id: &str, name: &str) -> AcpRegistryProbeModel {
    AcpRegistryProbeModel {
        id: id.to_owned(),
        name: name.to_owned(),
        description: None,
        reasoning_effort: None,
    }
}

fn probe(
    models: Vec<AcpRegistryProbeModel>,
    current_model_id: Option<&str>,
) -> AcpRegistryConfigurationProbeResult {
    AcpRegistryConfigurationProbeResult {
        probe: AcpRegistryProbeResult {
            instance_id: INSTANCE.to_owned(),
            ready: true,
            icon: None,
            agent_version: None,
            auth_methods: Vec::new(),
            session_management: AcpRegistrySessionManagement {
                can_list: false,
                can_load: false,
                can_resume: false,
                can_logout: false,
                can_delete: false,
                can_configure_providers: false,
            },
            models,
            current_model_id: current_model_id.map(str::to_owned),
            config_options: Vec::new(),
            model_option_ids: None,
        },
        slash_commands: Vec::new(),
        skills: Vec::new(),
    }
}

fn checked(
    settings_value: Value,
    inspection: AcpRegistryInspection,
    probe: Option<&AcpRegistryConfigurationProbeResult>,
    probe_error: Option<&AcpRegistryOperationError>,
) -> Provider {
    build_checked_acp_registry_snapshot(CheckedSnapshot {
        identity: &identity(),
        settings: &settings(settings_value),
        checked_at: CHECKED_AT,
        inspection: &SnapshotInspection::Inspected(inspection),
        probe,
        probe_error,
    })
}

fn checked_probe(agent_id: &str, result: &AcpRegistryConfigurationProbeResult) -> Provider {
    checked(
        json!({ "agentId": agent_id }),
        ready_inspection(Some("1.0.0"), "npx"),
        Some(result),
        None,
    )
}

fn provider_with_models(models: &[(&str, &str)], current_model_id: Option<&str>) -> Provider {
    let models = models.iter().map(|(id, name)| model(id, name)).collect();
    checked_probe("test-agent", &probe(models, current_model_id))
}

fn live(
    models: &[(&str, &str)],
    current_model_id: Option<&str>,
    from_select: Option<bool>,
) -> AcpRegistryLiveConfiguration {
    AcpRegistryLiveConfiguration {
        models: models.iter().map(|(id, name)| model(id, name)).collect(),
        current_model_id: current_model_id.map(str::to_owned),
        config_options: Vec::new(),
        model_option_ids: None,
        models_from_model_select: from_select,
    }
}

fn descriptors(value: Value) -> Vec<ProviderOptionDescriptor> {
    serde_json::from_value(value).expect("descriptors")
}

/// As TypeScript calls it: the previous models default to the provider's own.
fn apply(provider: &Provider, configuration: &AcpRegistryLiveConfiguration) -> Provider {
    let previous = models_of(provider).to_vec();
    apply_acp_registry_live_configuration(provider, configuration, &[], &previous, None)
}

fn models(provider: &Provider) -> &[Value] {
    models_of(provider)
}

fn find<'a>(provider: &'a Provider, slug: &str) -> &'a Value {
    models(provider)
        .iter()
        .find(|model| model["slug"] == slug)
        .expect("model")
}

fn slugs(provider: &Provider) -> Vec<&str> {
    models(provider)
        .iter()
        .filter_map(|model| model["slug"].as_str())
        .collect()
}

fn options_of(model: &Value) -> Value {
    Value::Array(option_descriptors_of(model))
}

fn option_ids(model: &Value) -> Vec<String> {
    option_descriptors_of(model)
        .iter()
        .filter_map(|option| option["id"].as_str().map(str::to_owned))
        .collect()
}

// driver.test.ts:115
#[test]
fn keeps_the_custom_model_display_name_and_options_saved_by_the_settings_editor() {
    let fast_mode = json!({ "id": "fast", "label": "Fast mode", "type": "boolean" });
    let snapshot = checked(
        json!({
            "agentId": "test-agent",
            "customModels": [{
                "slug": "gateway/my-model",
                "name": "My model",
                "capabilities": { "optionDescriptors": [fast_mode] },
            }],
        }),
        ready_inspection(Some("1.0.0"), "npx"),
        None,
        None,
    );
    let model = find(&snapshot, "gateway/my-model");
    assert_eq!(model["name"], "My model");
    assert_eq!(options_of(model), json!([fast_mode]));
}

// driver.test.ts:137
#[test]
fn shows_the_version_reported_by_a_local_acp_agent() {
    let version_of = |initialize_result: Value| {
        let started = AcpSessionRuntimeStartResult {
            session_id: "test-session".to_owned(),
            initialize_result,
            session_setup_result: json!({}),
        };
        let mut result = probe(Vec::new(), None);
        result.probe = acp_registry_probe_result(INSTANCE, &started, None, None, None);
        let snapshot = checked(
            json!({ "source": "local", "commandPath": "example" }),
            ready_inspection(None, "local"),
            Some(&result),
            None,
        );
        snapshot["version"].clone()
    };
    assert_eq!(
        version_of(json!({
            "protocolVersion": 1,
            "agentInfo": { "name": "Example agent", "version": "1.5.9" },
        })),
        "1.5.9"
    );
    assert_eq!(version_of(json!({ "protocolVersion": 1 })), Value::Null);
}

// driver.test.ts:172
#[test]
fn treats_a_live_empty_command_advertisement_as_an_authoritative_replacement() {
    let mut result = probe(Vec::new(), None);
    result.slash_commands = vec![AcpRegistrySlashCommand {
        name: "stale".to_owned(),
        description: None,
        input: None,
    }];
    result.skills = vec![AcpRegistrySkill {
        name: "stale-skill".to_owned(),
        description: None,
        path: "stale".to_owned(),
        scope: "project",
        enabled: true,
    }];
    let mut inspection = ready_inspection(Some("1.0.0"), "npx");
    if let AcpRegistryInspection::Ready {
        documentation_url, ..
    } = &mut inspection
    {
        *documentation_url = Some("https://example.test/agent/setup".to_owned());
    }
    let provider = checked(
        json!({ "agentId": "test-agent" }),
        inspection,
        Some(&result),
        None,
    );

    let empty = json!({ "slashCommands": [], "skills": [] });
    let replaced = apply_acp_registry_available_commands(&provider, Some(&empty));
    assert_eq!(replaced["slashCommands"], json!([]));
    assert_eq!(replaced["skills"], json!([]));
    assert_eq!(
        apply_acp_registry_available_commands(&provider, None)["slashCommands"],
        json!([{ "name": "stale" }])
    );
    assert_eq!(
        provider["iconUrl"],
        "https://cdn.agentclientprotocol.com/registry/v1/latest/test-agent.svg"
    );
    assert_eq!(provider["setup"]["canAuthenticate"], false);
    assert_eq!(
        provider["setup"]["documentationUrl"],
        "https://example.test/agent/setup"
    );
}

// driver.test.ts:218
#[test]
fn keeps_authentication_unknown_when_an_agent_permits_a_discovery_session_before_sign_in() {
    let mut result = probe(Vec::new(), None);
    result.probe.auth_methods = vec![auth_method("browser", "Browser", "agent")];
    let snapshot = checked_probe("test-agent", &result);
    assert_eq!(snapshot["auth"]["status"], "unknown");
    assert_eq!(snapshot["setup"]["canAuthenticate"], true);
    assert_eq!(
        apply(&snapshot, &live(&[], None, Some(false)))["auth"]["status"],
        "unknown"
    );
}

fn auth_method(id: &str, name: &str, method_type: &str) -> AcpRegistryProbeAuthMethod {
    AcpRegistryProbeAuthMethod {
        id: id.to_owned(),
        name: name.to_owned(),
        description: None,
        method_type: method_type.to_owned(),
        command: None,
        env_var_names: None,
        link: None,
    }
}

// driver.test.ts:255
#[test]
fn adds_clines_synthetic_thinking_option_to_live_models() {
    let provider = provider_with_models(&[("m", "M")], Some("m"));
    let updated = apply_acp_registry_live_configuration(
        &provider,
        &live(&[("m", "M")], Some("m"), Some(true)),
        &[],
        models(&provider),
        Some("high"),
    );
    let option = option_descriptors_of(find(&updated, "m"))
        .into_iter()
        .find(|option| option["id"] == CLINE_THINKING_OPTION_ID)
        .expect("thinking");
    assert_eq!(option["role"], "reasoning");
    assert_eq!(option["currentValue"], "high");
}

fn select(id: &str, label: &str, value: &str, choice: &str) -> Value {
    json!({
        "id": id,
        "label": label,
        "type": "select",
        "options": [{ "id": value, "label": choice }],
        "currentValue": value,
    })
}

// driver.test.ts:280
#[test]
fn overlays_live_configuration_without_dropping_probe_owned_session_capabilities() {
    let mut result = probe(
        vec![model("probe-model", "Probe model")],
        Some("probe-model"),
    );
    result.probe.session_management = AcpRegistrySessionManagement {
        can_list: true,
        can_load: true,
        can_resume: true,
        can_logout: true,
        can_delete: true,
        can_configure_providers: true,
    };
    let provider = checked_probe("test-agent", &result);

    let updated = apply(
        &provider,
        &live(
            &[("live-model", "Live model")],
            Some("live-model"),
            Some(false),
        ),
    );
    assert_eq!(
        updated["auth"],
        json!({ "status": "unknown", "canLogout": true })
    );
    assert_eq!(updated["nativeSessions"]["canList"], true);
    assert_eq!(updated["nativeSessions"]["canLoad"], true);
    assert_eq!(updated["nativeSessions"]["canResume"], true);
    assert_eq!(slugs(&updated), ["live-model"]);
    assert_eq!(models(&updated)[0]["isDefault"], true);

    assert_eq!(
        models(&apply(&provider, &live(&[], None, Some(false)))),
        models(&provider)
    );

    let effort = select("effort", "Effort", "high", "High");
    let mut options_only = live(&[], None, Some(false));
    options_only.config_options = descriptors(json!([effort]));
    let updated = apply(&provider, &options_only);
    assert_eq!(slugs(&updated), ["probe-model"]);
    assert_eq!(models(&updated)[0]["isDefault"], true);
    assert_eq!(option_ids(&models(&updated)[0]), ["effort"]);
    assert_eq!(options_of(&models(&updated)[0])[0]["currentValue"], "high");

    // Session configOptions describe the current model only.
    let shared_mode = select("mode", "Mode", "ask", "Ask");
    let two = [("glm", "GLM"), ("opus", "Opus")];
    let mut on_glm = live(&two, Some("glm"), None);
    on_glm.config_options = descriptors(json!([effort, shared_mode]));
    on_glm.model_option_ids = Some(vec!["effort".to_owned()]);
    let after_glm = apply(&provider, &on_glm);
    assert_eq!(option_ids(find(&after_glm, "glm")), ["effort", "mode"]);
    assert_eq!(options_of(find(&after_glm, "opus")), json!([shared_mode]));
    // A later session on another model keeps the options learned for this one.
    let mut thinking = effort.clone();
    thinking["id"] = json!("thinking");
    let mut on_opus = live(&two, Some("opus"), None);
    on_opus.config_options = descriptors(json!([thinking, shared_mode]));
    on_opus.model_option_ids = Some(vec!["thinking".to_owned()]);
    let after_opus = apply(&after_glm, &on_opus);
    assert_eq!(option_ids(find(&after_opus, "glm")), ["mode", "effort"]);
    assert_eq!(option_ids(find(&after_opus, "opus")), ["thinking", "mode"]);

    // Other models take the levels they advertise in `_meta`.
    let advertised = normalize_acp_registry_live_configuration(
        &json!([{
            "id": "effort",
            "name": "Effort",
            "category": "thought_level",
            "type": "select",
            "currentValue": "high",
            "options": [{ "value": "high", "name": "High" }],
        }]),
        None,
        Some(&json!({
            "currentModelId": "opus",
            "availableModels": [
                { "modelId": "opus", "name": "Opus" },
                {
                    "modelId": "haiku",
                    "name": "Haiku",
                    "_meta": {
                        "reasoningEfforts": [{ "value": "low", "label": "Low" }],
                        "reasoningEffort": "low",
                    },
                },
                { "modelId": "glm", "name": "GLM", "_meta": { "supportsReasoningEffort": false } },
            ],
        })),
    );
    let mut reasoning = effort.clone();
    reasoning["role"] = json!("reasoning");
    let mut low = reasoning.clone();
    low["options"] = json!([{ "id": "low", "label": "Low" }]);
    low["currentValue"] = json!("low");
    let got: Vec<Value> = models(&apply(&provider, &advertised))
        .iter()
        .map(options_of)
        .collect();
    assert_eq!(got, [json!([reasoning]), json!([low]), json!([])]);
}

// driver.test.ts:453
#[test]
fn keeps_each_mistral_vibe_models_own_thinking_levels() {
    let provider = checked(
        json!({ "agentId": "mistral-vibe" }),
        ready_inspection(Some("3.1.1"), "binary"),
        Some(&probe(Vec::new(), None)),
        None,
    );
    // Mistral Vibe 3.1.1 sends its levels under category "thinking", for the session's model only.
    let session = |model: &str, levels: &[&str]| {
        let choices = |values: &[&str]| -> Vec<Value> {
            values
                .iter()
                .map(|value| json!({ "value": value, "name": value }))
                .collect()
        };
        normalize_acp_registry_live_configuration(
            &json!([
                {
                    "id": "model",
                    "name": "Model",
                    "category": "model",
                    "type": "select",
                    "currentValue": model,
                    "options": choices(&["mistral-large-4-0-3", "mistral-medium-3.5"]),
                },
                {
                    "id": "thinking",
                    "name": "Thinking",
                    "category": "thinking",
                    "type": "select",
                    "currentValue": "high",
                    "options": choices(levels),
                },
            ]),
            None,
            None,
        )
    };
    let thinking = |levels: &[&str]| {
        let options: Vec<Value> = levels
            .iter()
            .map(|id| json!({ "id": id, "label": id }))
            .collect();
        json!([{
            "id": "thinking",
            "label": "Thinking",
            "type": "select",
            "options": options,
            "currentValue": "high",
            "role": "reasoning",
        }])
    };
    let described = |snapshot: &Provider| -> Vec<(String, Value)> {
        models(snapshot)
            .iter()
            .map(|model| {
                let slug = model["slug"].as_str().unwrap_or_default().to_owned();
                (slug, options_of(model))
            })
            .collect()
    };
    let large = "mistral-large-4-0-3".to_owned();
    let medium = "mistral-medium-3.5".to_owned();

    let on_large = apply(&provider, &session(&large, &["low", "medium", "high"]));
    assert_eq!(
        described(&on_large),
        [
            (large.clone(), thinking(&["low", "medium", "high"])),
            (medium.clone(), json!([])),
        ]
    );
    let on_medium = apply(&on_large, &session(&medium, &["off", "high"]));
    assert_eq!(
        described(&on_medium),
        [
            (large, thinking(&["low", "medium", "high"])),
            (medium, thinking(&["off", "high"])),
        ]
    );
}

// driver.test.ts:533
#[test]
fn projects_discovery_without_claiming_authentication_when_no_login_methods_are_advertised() {
    let mut result = probe(
        vec![model("gpt-discovered", "GPT Discovered")],
        Some("gpt-discovered"),
    );
    result.slash_commands = vec![AcpRegistrySlashCommand {
        name: "plan".to_owned(),
        description: Some("Create a plan".to_owned()),
        input: None,
    }];
    result.skills = vec![AcpRegistrySkill {
        name: "workspace-skill".to_owned(),
        description: None,
        path: "acp://skill/workspace-skill".to_owned(),
        scope: "project",
        enabled: true,
    }];
    let snapshot = checked(
        json!({ "agentId": "test-agent", "customModels": [" custom-model ", "gpt-discovered"] }),
        ready_inspection(Some("1.0.0"), "npx"),
        Some(&result),
        None,
    );

    assert_eq!(
        snapshot["auth"],
        json!({ "status": "unknown", "canLogout": false })
    );
    assert_eq!(snapshot.get("supportsTextGeneration"), None);
    let listed: Vec<(&Value, &Value, &Value, Option<&Value>)> = models(&snapshot)
        .iter()
        .map(|model| {
            (
                &model["slug"],
                &model["name"],
                &model["isCustom"],
                model.get("isDefault"),
            )
        })
        .collect();
    assert_eq!(
        json!(listed),
        json!([
            ["gpt-discovered", "GPT Discovered", false, true],
            ["custom-model", "custom-model", true, null],
        ])
    );
    assert_eq!(snapshot["slashCommands"][0]["name"], "plan");
    assert_eq!(snapshot["slashCommands"][0]["description"], "Create a plan");
    assert_eq!(snapshot["skills"][0]["name"], "workspace-skill");
    assert_eq!(snapshot["skills"][0]["path"], "acp://skill/workspace-skill");
    assert_eq!(snapshot["skills"][0]["enabled"], true);
}

// driver.test.ts:594
#[test]
fn keeps_a_default_model_only_when_the_agent_advertises_none() {
    let snapshot = checked(
        json!({ "agentId": "test-agent" }),
        ready_inspection(Some("1.0.0"), "uvx"),
        Some(&probe(Vec::new(), None)),
        None,
    );
    assert_eq!(slugs(&snapshot), ["default"]);
    assert_eq!(models(&snapshot)[0]["isDefault"], true);
}

// driver.test.ts:625
#[test]
fn reports_failed_authentication_after_successful_registry_and_local_inspection() {
    for source in ["registry", "local"] {
        let local = source == "local";
        let mut value = json!({ "source": source, "authMethodId": "grok-login" });
        value[if local { "commandPath" } else { "agentId" }] = json!("test-agent");
        let mut error = AcpRegistryOperationError {
            reason: "authentication_failed".to_owned(),
            message: "Login required.".to_owned(),
            auth_methods: None,
            auth_action: None,
            cause: None,
        };
        error.auth_methods = Some(vec![
            auth_method("api-key", "API key", "env_var"),
            auth_method("grok-login", "Log in with Grok", "agent"),
        ]);
        let version = (!local).then_some("1.0.0");
        let snapshot = checked(
            value,
            ready_inspection(version, if local { "local" } else { "binary" }),
            None,
            Some(&error),
        );
        assert_eq!(snapshot["installed"], true);
        assert_eq!(snapshot["version"], json!(version));
        assert_eq!(snapshot["status"], "warning");
        assert_eq!(snapshot["setup"]["canAuthenticate"], true);
        assert_eq!(snapshot["auth"]["status"], "unauthenticated");
        assert_eq!(snapshot["auth"]["type"], "agent");
        assert_eq!(snapshot["auth"]["label"], "Log in with Grok");
        assert_eq!(
            snapshot["message"],
            "Sign in in provider settings using \"Log in with Grok\"."
        );
    }
}

struct Catalog {
    inspection: Option<AcpRegistryInspection>,
    distribution: &'static str,
    spawn: Option<AcpSpawnInput>,
}

impl AcpRegistryCatalog for Catalog {
    fn resolve<'a>(
        &'a self,
        _settings: &'a AcpRegistrySettings,
        _cwd: &'a str,
        _environment: &'a HashMap<String, String>,
    ) -> BoxFuture<'a, Result<ResolvedAcpRegistryAgent, AcpRegistryError>> {
        let Some(spawn) = self.spawn.clone() else {
            panic!("unused resolve")
        };
        ready(Ok(ResolvedAcpRegistryAgent {
            agent: None,
            distribution: self.distribution.to_owned(),
            spawn,
        }))
        .boxed()
    }
}

impl AcpRegistryAuthCatalog for Catalog {
    fn inspect<'a>(
        &'a self,
        _settings: &'a AcpRegistrySettings,
        _environment: &'a HashMap<String, String>,
    ) -> BoxFuture<'a, Result<AcpRegistryInspection, AcpRegistryError>> {
        let Some(inspection) = self.inspection.clone() else {
            panic!("inspected during creation")
        };
        ready(Ok(inspection)).boxed()
    }
}

fn inspected(version: &str) -> Catalog {
    Catalog {
        inspection: Some(ready_inspection(Some(version), "npx")),
        distribution: "npx",
        spawn: None,
    }
}

// driver.test.ts:677
#[tokio::test]
async fn runs_the_disposable_probe_only_after_local_inspection_is_ready() {
    let environment = HashMap::from([("PATH".to_owned(), "/provider/bin".to_owned())]);
    let received = Arc::<Mutex<Option<HashMap<String, String>>>>::default();
    let kept = Arc::clone(&received);
    let run: AcpRegistryConfigurationProbe =
        Arc::new(move |input: AcpRegistryConfigurationProbeInput| {
            *kept.lock().unwrap_or_else(PoisonError::into_inner) = Some(input.environment);
            let mut result = probe(
                vec![model("agent-model", "Agent Model")],
                Some("agent-model"),
            );
            result.slash_commands = vec![AcpRegistrySlashCommand {
                name: "review".to_owned(),
                description: None,
                input: None,
            }];
            ready(Ok(result)).boxed()
        });
    let snapshot = check_acp_registry_provider_status(
        CheckProviderStatus {
            identity: &identity(),
            settings: &settings(json!({ "agentId": "test-agent" })),
            cwd: "/workspace",
            environment: &environment,
            model_discovery: None,
            checked_at: CHECKED_AT,
        },
        &inspected("1.0.0"),
        &run,
    )
    .await;

    let mut expected = environment.clone();
    expected.insert("MISE_OFFLINE".to_owned(), "1".to_owned());
    assert_eq!(
        *received.lock().unwrap_or_else(PoisonError::into_inner),
        Some(expected)
    );
    assert_eq!(snapshot["auth"]["status"], "unknown");
    assert_eq!(slugs(&snapshot), ["agent-model"]);
    assert_eq!(snapshot["slashCommands"], json!([{ "name": "review" }]));
    assert_eq!(snapshot["skills"], json!([]));
}

// driver.test.ts:729
#[tokio::test]
async fn publishes_concrete_local_readiness_before_background_acp_discovery() {
    let environment = HashMap::from([("PATH".to_owned(), "/provider/bin".to_owned())]);
    let snapshot = check_acp_registry_provider_readiness(
        &identity(),
        &settings(json!({ "agentId": "test-agent" })),
        &environment,
        CHECKED_AT,
        &inspected("1.0.0"),
    )
    .await;
    assert_eq!(snapshot["installed"], true);
    assert_eq!(snapshot["status"], "ready");
    assert_eq!(snapshot["version"], "1.0.0");
    assert_eq!(snapshot["auth"]["status"], "unknown");
    assert_eq!(
        snapshot["message"],
        "Checking ACP authentication, models, and commands in the background..."
    );
}

const PROBED: [(&str, &str); 3] = [("auto", "Auto"), ("qmodel", "Qwen"), ("kmodel", "Kimi")];

// driver.test.ts:757
#[test]
fn keeps_a_richer_probed_catalog_when_a_live_session_reports_one_provisional_model() {
    let provider = provider_with_models(&PROBED, Some("auto"));

    let fallback = apply(
        &provider,
        &live(&[("smodel", "Default")], Some("smodel"), Some(false)),
    );
    assert_eq!(slugs(&fallback), ["auto", "qmodel", "kmodel"]);
    assert_eq!(find(&fallback, "auto")["isDefault"], true);

    let selected = apply(
        &provider,
        &live(&[("auto", "Auto")], Some("qmodel"), Some(false)),
    );
    assert_eq!(slugs(&selected), ["auto", "qmodel", "kmodel"]);
    assert_eq!(find(&selected, "qmodel")["isDefault"], true);
    assert_ne!(find(&selected, "auto")["isDefault"], true);
}

// driver.test.ts:795
#[test]
fn honors_an_explicit_single_model_select_even_when_it_is_absent_from_the_probe_catalog() {
    let provider = provider_with_models(&PROBED, Some("auto"));

    let entitled = apply(
        &provider,
        &live(&[("gmodel", "GPT-Pro")], Some("gmodel"), Some(true)),
    );
    assert_eq!(slugs(&entitled), ["gmodel"]);
    assert_eq!(find(&entitled, "gmodel")["isDefault"], true);

    let narrowed = apply(
        &provider,
        &live(&[("qmodel", "Qwen")], Some("qmodel"), Some(true)),
    );
    assert_eq!(slugs(&narrowed), ["qmodel"]);
    assert_eq!(find(&narrowed, "qmodel")["isDefault"], true);
}

// driver.test.ts:834
#[test]
fn never_re_probes_an_agent_that_cannot_delete_its_probe_sessions() {
    let provider = provider_with_models(&[], None);
    assert_eq!(provider["nativeSessions"]["canDelete"], false);
    assert_eq!(acp_registry_probe_expires_at(&provider, 1_000), None);
}

// driver.test.ts:840
#[test]
fn reuses_a_local_probe_until_expiry_even_when_inspection_has_no_version() {
    let entry = AcpRegistryEnrichmentEntry {
        provider: provider_with_models(&[], None),
        expires_at: Some(1_000),
    };
    assert!(is_acp_registry_cache_valid(&entry, None, true, 999));
    assert!(!is_acp_registry_cache_valid(&entry, None, true, 1_000));
    assert!(!is_acp_registry_cache_valid(
        &entry,
        Some("2.0.0"),
        false,
        999
    ));
    assert!(is_acp_registry_cache_valid(
        &entry,
        Some("1.0.0"),
        false,
        999
    ));
}

// Not in the TypeScript tests: a failed probe is cached like a ready one, so repeated checks do
// not start the agent again until the retry delay passes or the cache is invalidated.
#[test]
fn reuses_a_failed_probe_until_its_retry_delay_and_skips_it_after_refresh() {
    let failure = provider_with_models(&[], None);
    let mut failed_provider = Provider::new();
    failed_provider.insert("status".to_owned(), json!("warning"));
    failed_provider.insert("auth".to_owned(), json!({ "status": "unauthenticated" }));
    failed_provider.insert("version".to_owned(), json!("1.0.0"));
    failed_provider.insert("models".to_owned(), failure["models"].clone());
    let entry = AcpRegistryEnrichmentEntry {
        provider: failed_provider,
        expires_at: Some(1_000 + PROBE_FAILURE_TTL_MS),
    };
    assert!(is_acp_registry_cache_valid(
        &entry,
        Some("1.0.0"),
        false,
        1_000
    ));
    assert!(is_acp_registry_cache_valid(
        &entry,
        Some("1.0.0"),
        false,
        1_000 + PROBE_FAILURE_TTL_MS - 1
    ));
    assert!(!is_acp_registry_cache_valid(
        &entry,
        Some("1.0.0"),
        false,
        1_000 + PROBE_FAILURE_TTL_MS
    ));
    assert!(!is_acp_registry_cache_valid(
        &entry,
        Some("2.0.0"),
        false,
        1_000
    ));
}

fn settled() -> AcpRegistryLiveConfiguration {
    live(&PROBED, Some("auto"), Some(true))
}

fn cache_of(provider: Provider) -> AcpRegistryEnrichmentCache {
    AcpRegistryEnrichmentCache {
        generation: 1,
        entry: Some(AcpRegistryEnrichmentEntry {
            provider,
            expires_at: Some(1_000),
        }),
    }
}

fn single_default() -> Provider {
    provider_with_models(&[("smodel", "Default")], Some("smodel"))
}

// driver.test.ts:858
#[test]
fn does_not_renew_the_cache_deadline_when_live_configuration_is_replayed_unchanged() {
    let cache = cache_of(provider_with_models(&PROBED, Some("auto")));
    let replayed =
        update_acp_registry_enrichment_cache(cache.clone(), &settled(), &[], 2_000, None);
    assert_eq!(replayed, cache);
}

// driver.test.ts:873
#[test]
fn updates_the_cache_and_promotes_the_expiry_when_live_configuration_discovers_a_catalog() {
    let updated = update_acp_registry_enrichment_cache(
        cache_of(single_default()),
        &settled(),
        &[],
        5_000,
        None,
    );
    assert_eq!(updated.generation, 2);
    let entry = updated.entry.expect("entry");
    assert_eq!(slugs(&entry.provider), ["auto", "qmodel", "kmodel"]);
    assert_eq!(entry.expires_at, Some(5_000 + 15 * 60 * 1_000));
}

// driver.test.ts:892
#[test]
fn keeps_clines_thinking_option_when_live_configuration_refreshes_the_cache() {
    let updated = update_acp_registry_enrichment_cache(
        cache_of(single_default()),
        &settled(),
        &[],
        5_000,
        Some(""),
    );
    let entry = updated.entry.expect("entry");
    for model in models(&entry.provider) {
        assert!(
            option_descriptors_of(model)
                .iter()
                .any(|option| option["id"] == CLINE_THINKING_OPTION_ID
                    && option["role"] == "reasoning")
        );
    }
}

// driver.test.ts:914
#[test]
fn advances_the_cache_epoch_when_a_live_update_arrives_before_any_probe_lands() {
    let cache = AcpRegistryEnrichmentCache {
        generation: 4,
        entry: None,
    };
    let updated = update_acp_registry_enrichment_cache(cache, &settled(), &[], 5_000, None);
    assert_eq!(updated.generation, 5);
    assert_eq!(updated.entry, None);
}

// driver.test.ts:930
#[test]
fn counts_choices_inside_option_groups_and_available_model_state() {
    let option = |current: &str, options: Value| {
        json!([{
            "id": "model",
            "name": "Model",
            "type": "select",
            "category": "model",
            "currentValue": current,
            "options": options,
        }])
    };
    let grouped = option(
        "auto",
        json!([{
            "groupId": "qwen",
            "name": "Qwen",
            "options": [
                { "value": "auto", "name": "Auto" },
                { "value": "qmodel", "name": "Qwen3.8-Max" },
            ],
        }]),
    );
    assert!(acp_registry_advertises_model_catalog(Some(&grouped), None));
    let single = option("smodel", json!([{ "value": "smodel", "name": "Sonus" }]));
    assert!(!acp_registry_advertises_model_catalog(Some(&single), None));
    assert!(!acp_registry_advertises_model_catalog(None, None));
    let state = json!({
        "availableModels": [
            { "modelId": "auto", "name": "Auto" },
            { "modelId": "qmodel", "name": "Qwen" },
        ],
        "currentModelId": "auto",
    });
    assert!(acp_registry_advertises_model_catalog(None, Some(&state)));
}

fn selection(thinking: Option<&str>) -> ModelSelection {
    let mut value = json!({ "instanceId": "cline_test", "model": "cline-model" });
    if let Some(thinking) = thinking {
        value["options"] = json!([{ "id": CLINE_THINKING_OPTION_ID, "value": thinking }]);
    }
    serde_json::from_value(value).expect("selection")
}

fn thinking_of(thinking: Option<&str>) -> String {
    cline_thinking_for_selection(Some(&selection(thinking)), "medium")
}

// clineThinking.test.ts:21
#[test]
fn gives_each_session_of_one_instance_its_own_level_in_any_order() {
    assert_eq!(thinking_of(Some("high")), "high");
    assert_eq!(thinking_of(Some("low")), "low");
    // Re-reading the first session is unaffected by the second one's level.
    assert_eq!(thinking_of(Some("high")), "high");
}

// clineThinking.test.ts:28
#[test]
fn falls_back_to_the_instance_default_for_an_unset_or_unknown_level() {
    assert_eq!(thinking_of(Some("default")), "medium");
    assert_eq!(thinking_of(Some("turbo")), "medium");
    assert_eq!(thinking_of(None), "medium");
    assert_eq!(cline_thinking_for_selection(None, "medium"), "medium");
}

const FAKE_AGENT: &str = r#"
import { readFileSync } from "node:fs";
import { createInterface } from "node:readline";
const send = (message) => process.stdout.write(JSON.stringify({ jsonrpc: "2.0", ...message }) + "\n");
createInterface({ input: process.stdin }).on("line", (line) => {
  const { id, method } = JSON.parse(line);
  if (id === undefined) return;
  if (method === "initialize") {
    send({
      id,
      result: { protocolVersion: 1, agentCapabilities: {}, authMethods: [], agentInfo: { name: "fake", version: "1.5.9" } },
    });
  } else if (method === "session/new") {
    const modelIds = JSON.parse(readFileSync(process.argv[2], "utf8"));
    send({
      id,
      result: {
        sessionId: "probe-session",
        models: {
          currentModelId: modelIds[0],
          availableModels: modelIds.map((modelId) => ({ modelId, name: modelId })),
        },
      },
    });
    send({
      method: "session/update",
      params: {
        sessionId: "probe-session",
        update: { sessionUpdate: "available_commands_update", availableCommands: [] },
      },
    });
  } else {
    send({ id, result: {} });
  }
});
"#;

/// Reports `effort` levels for its current model only and logs each model switch.
const PER_MODEL_EFFORT_AGENT: &str = r#"
import { appendFileSync, readFileSync } from "node:fs";
import { createInterface } from "node:readline";
const [logPath, modelsPath] = process.argv.slice(2);
const levels = JSON.parse(readFileSync(modelsPath, "utf8"));
const modelIds = Object.keys(levels);
let current = modelIds[0];
const send = (message) => process.stdout.write(JSON.stringify({ jsonrpc: "2.0", ...message }) + "\n");
const configOptions = () => [
  {
    id: "model",
    name: "Model",
    category: "model",
    type: "select",
    currentValue: current,
    options: modelIds.map((value) => ({ value, name: value })),
  },
  ...(levels[current] === null
    ? []
    : [
        {
          id: "effort",
          name: "Effort",
          category: "thought_level",
          type: "select",
          currentValue: levels[current][0],
          options: levels[current].map((value) => ({ value, name: value })),
        },
      ]),
];
createInterface({ input: process.stdin }).on("line", (line) => {
  const { id, method, params } = JSON.parse(line);
  if (id === undefined) return;
  if (method === "initialize") {
    send({ id, result: { protocolVersion: 1, agentCapabilities: {}, authMethods: [] } });
  } else if (method === "session/new") {
    send({ id, result: { sessionId: "probe-session", configOptions: configOptions() } });
    send({
      method: "session/update",
      params: {
        sessionId: "probe-session",
        update: { sessionUpdate: "available_commands_update", availableCommands: [] },
      },
    });
  } else if (method === "session/set_config_option" && params.configId === "model") {
    appendFileSync(logPath, params.value + "\n");
    current = params.value;
    send({ id, result: { configOptions: configOptions() } });
  } else {
    send({ id, result: {} });
  }
});
"#;

/// `driverLayer`: one server's services, in folders of its own.
struct Server {
    folder: tempfile::TempDir,
    coordinator: AcpRegistryRuntimeCoordinator,
    settings: Arc<Mutex<Value>>,
}

impl Server {
    fn new() -> Self {
        Self {
            folder: tempfile::tempdir().expect("folder"),
            coordinator: make_coordinator(),
            settings: Arc::new(Mutex::new(json!({}))),
        }
    }

    fn path(&self, name: &str) -> String {
        self.folder.path().join(name).to_string_lossy().into_owned()
    }

    fn write(&self, name: &str, contents: &str) -> String {
        std::fs::write(self.folder.path().join(name), contents).expect("write");
        self.path(name)
    }

    fn agent(&self, script: &str, arguments: &[&str]) -> AcpSpawnInput {
        let mut args = vec![self.write("agent.mjs", script)];
        args.extend(arguments.iter().map(|argument| (*argument).to_owned()));
        AcpSpawnInput {
            command: "node".to_owned(),
            args,
            cwd: self.path(""),
            env: None,
            extend_env: None,
            shell: Some(false),
        }
    }

    async fn create(
        &self,
        instance_id: &str,
        config: Value,
        catalog: Catalog,
    ) -> AcpRegistryProviderInstance {
        let home = self.path("");
        let mut adapter = acp_services(&home);
        adapter.adapter.paths.provider_status_cache_dir = self.path("status");
        let (spawn_and_collect, _launches) = recording_spawner(|_| (String::new(), 0));
        let mut snapshot = snapshot_services(spawn_and_collect);
        let kept = Arc::clone(&self.settings);
        snapshot.get_settings =
            Arc::new(move || Ok(kept.lock().unwrap_or_else(PoisonError::into_inner).clone()));
        let runtimes = Arc::new(AcpRegistryRuntimes::new(host()));
        let env = AcpRegistryDriverEnv {
            adapter,
            snapshot,
            catalog: Arc::new(catalog),
            runtimes: Arc::clone(&runtimes) as _,
            auth_runtimes: runtimes,
            pty: None,
            runtime_coordinator: Some(self.coordinator.clone()),
            // Only a local `kilo acp` instance runs on OpenCode's core.
            kilo: KiloAcp {
                make_kilo_context_limits: Arc::new(|_, _| panic!("not used")),
                context_window_from_error: Arc::new(|_| None),
                prompt_error_text: Arc::new(|_| String::new()),
                make_kilo_compaction_normalizer: Arc::new(|| panic!("not used")),
            },
            continuation_requests: Arc::new(|_| ready(()).boxed()),
            kilo_serve: KiloServeEnv {
                open_code: Setup::v2().env(),
                post_json: Arc::new(|_, _, _| panic!("not used")),
                provider_status_cache_dir: self.path("status"),
            },
            cwd: home,
        };
        let mut input = create_input(instance_id, settings(config));
        input.display_name = Some("Test ACP".to_owned());
        create_acp_registry_provider_instance(input, env)
            .await
            .expect("instance")
    }
}

struct Instance {
    created: AcpRegistryProviderInstance,
}

impl Instance {
    fn snapshot(
        &self,
    ) -> &crate::provider_core::server_driver_snapshot::DriverSnapshot<AcpRegistrySettings> {
        match &self.created.snapshot {
            AcpRegistrySnapshot::Registry(snapshot) => snapshot,
            AcpRegistrySnapshot::KiloServe(_) => panic!("on kilo serve"),
        }
    }

    fn changes(&self) -> BoxStream<'_, ServerProvider> {
        self.snapshot().stream_changes()
    }

    async fn get(&self) -> Value {
        json!(self.snapshot().get_snapshot().await)
    }

    async fn refresh(&self) {
        self.snapshot().refresh().await;
    }

    async fn invalidate_caches(&self) {
        let invalidate = self.created.instance.invalidate_caches.as_ref();
        invalidate.expect("invalidate")().await;
    }
}

async fn until(
    mut changes: BoxStream<'_, ServerProvider>,
    matches: impl Fn(&Value) -> bool,
) -> Value {
    within(async {
        loop {
            let next = json!(changes.next().await.expect("changes"));
            if matches(&next) {
                return next;
            }
        }
    })
    .await
}

fn listed(snapshot: &Value) -> Vec<String> {
    snapshot["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|model| model["slug"].as_str().map(str::to_owned))
        .collect()
}

fn encode(configuration: &AcpRegistryLiveConfiguration) -> Value {
    let mut value = json!({
        "models": configuration.models,
        "configOptions": configuration.config_options,
    });
    if let Some(current_model_id) = &configuration.current_model_id {
        value["currentModelId"] = json!(current_model_id);
    }
    if let Some(model_option_ids) = &configuration.model_option_ids {
        value["modelOptionIds"] = json!(model_option_ids);
    }
    if let Some(from_select) = configuration.models_from_model_select {
        value["modelsFromModelSelect"] = json!(from_select);
    }
    value
}

fn model_state(current: &str, ids: &[&str]) -> Value {
    let available: Vec<Value> = ids
        .iter()
        .map(|id| json!({ "modelId": id, "name": id }))
        .collect();
    json!({ "currentModelId": current, "availableModels": available })
}

// driver.test.ts:1095
#[tokio::test]
async fn creates_without_inspecting_the_agent_which_may_fetch_the_registry() {
    let server = Server::new();
    let catalog = Catalog {
        inspection: None,
        distribution: "npx",
        spawn: None,
    };
    let instance = Instance {
        created: server
            .create(INSTANCE, json!({ "agentId": "test-agent" }), catalog)
            .await,
    };
    let snapshot = instance.get().await;
    assert_eq!(snapshot["installed"], false);
    assert_eq!(
        snapshot["message"],
        "Checking ACP Registry agent readiness..."
    );
}

// driver.test.ts:1116
#[tokio::test]
async fn drops_cached_and_session_reported_models_when_its_caches_are_invalidated() {
    let server = Server::new();
    let models_path = server.write("models.json", r#"["old-model","other-model"]"#);
    let mut catalog = inspected("1.0.0");
    catalog.spawn = Some(server.agent(FAKE_AGENT, &[&models_path]));
    let instance = Instance {
        created: server
            .create(INSTANCE, json!({ "agentId": "test-agent" }), catalog)
            .await,
    };

    let probed = instance.changes();
    tokio::join!(
        until(probed, |snapshot| listed(snapshot)
            == ["old-model", "other-model"]),
        instance.refresh(),
    );
    let session = normalize_acp_registry_live_configuration(
        &json!([]),
        None,
        Some(&model_state("old-model", &["old-model", "session-model"])),
    );
    server
        .coordinator
        .publish_live_configuration(INSTANCE, encode(&session))
        .await;
    server.write("models.json", r#"["old-model","new-model"]"#);

    let refreshed = instance.changes();
    tokio::join!(
        until(refreshed, |snapshot| listed(snapshot)
            == ["old-model", "new-model"]),
        async {
            instance.invalidate_caches().await;
            instance.refresh().await;
        },
    );
}

/// Node leaves the agent without `nativeSessions` until its next refresh.
#[tokio::test]
async fn probes_again_after_a_start_that_the_probe_gave_way_to() {
    let server = Server::new();
    let models_path = server.write("models.json", r#"["model-a"]"#);
    let mut catalog = inspected("1.0.0");
    catalog.spawn = Some(server.agent(FAKE_AGENT, &[&models_path]));
    let (started, is_started) = tokio::sync::oneshot::channel();
    let (release, released) = tokio::sync::oneshot::channel::<()>();
    let coordinator = server.coordinator.clone();
    let starting = tokio::spawn(async move {
        let start = move || async move {
            let _ = started.send(());
            released.await
        };
        coordinator
            .with_foreground_startup("test-agent", start)
            .await
    });
    is_started.await.expect("start");
    let instance = Instance {
        created: server
            .create(INSTANCE, json!({ "agentId": "test-agent" }), catalog)
            .await,
    };
    instance.refresh().await;
    let waiting = instance.get().await;
    assert_eq!(waiting["installed"], true);
    assert_eq!(waiting["nativeSessions"], Value::Null);

    let probed = instance.changes();
    release.send(()).expect("release");
    let probed = until(probed, |snapshot| !snapshot["nativeSessions"].is_null()).await;
    assert_eq!(listed(&probed), ["model-a"]);
    starting.await.expect("task").expect("start");
}

// driver.test.ts:1183
#[tokio::test]
async fn keeps_a_local_agents_reported_version_through_the_next_readiness_check() {
    let server = Server::new();
    let models_path = server.write("models.json", r#"["model-a"]"#);
    let catalog = Catalog {
        inspection: Some(ready_inspection(None, "local")),
        distribution: "local",
        spawn: Some(server.agent(FAKE_AGENT, &[&models_path])),
    };
    let config = json!({ "source": "local", "commandPath": "agent" });
    let instance = Instance {
        created: server.create(INSTANCE, config, catalog).await,
    };
    let probed = instance.changes();
    tokio::join!(
        until(probed, |snapshot| snapshot["version"] == "1.5.9"),
        instance.refresh(),
    );

    let published = instance.changes();
    let (next, ()) = tokio::join!(until(published, |_| true), async {
        instance.invalidate_caches().await;
        instance.refresh().await;
    });
    assert_eq!(next["version"], "1.5.9");
}

fn effort_ids(snapshot: &Value) -> String {
    let models = snapshot["models"].as_array().cloned().unwrap_or_default();
    let described: Vec<String> = models
        .iter()
        .map(|model| {
            format!(
                "{}:{}",
                model["slug"].as_str().unwrap_or_default(),
                option_ids(model).join("+")
            )
        })
        .collect();
    described.join(",")
}

// driver.test.ts:1233
#[tokio::test]
async fn keeps_options_learned_for_each_model_across_a_refresh() {
    let server = Server::new();
    let models_path = server.write("models.json", r#"["model-a","model-b"]"#);
    let mut catalog = inspected("1.0.0");
    catalog.spawn = Some(server.agent(FAKE_AGENT, &[&models_path]));
    let instance = Instance {
        created: server
            .create(INSTANCE, json!({ "agentId": "test-agent" }), catalog)
            .await,
    };
    let session = |current: &str| {
        encode(&normalize_acp_registry_live_configuration(
            &json!([{
                "id": "effort",
                "name": "Effort",
                "category": "thought_level",
                "type": "select",
                "currentValue": "high",
                "options": [{ "value": "low", "name": "Low" }, { "value": "high", "name": "High" }],
            }]),
            None,
            Some(&model_state(current, &["model-a", "model-b"])),
        ))
    };

    let probed = instance.changes();
    tokio::join!(
        until(probed, |snapshot| effort_ids(snapshot)
            == "model-a:,model-b:"),
        instance.refresh(),
    );
    let learned = instance.changes();
    tokio::join!(
        until(learned, |snapshot| effort_ids(snapshot)
            == "model-a:effort,model-b:effort"),
        async {
            for current in ["model-b", "model-a"] {
                server
                    .coordinator
                    .publish_live_configuration(INSTANCE, session(current))
                    .await;
            }
        },
    );

    instance.refresh().await;
    assert_eq!(
        effort_ids(&instance.get().await),
        "model-a:effort,model-b:effort"
    );
}

/// `makePerModelEffortAgent`.
struct EffortAgent {
    spawn: AcpSpawnInput,
    log: String,
}

impl EffortAgent {
    fn new(server: &Server, levels: &str) -> Self {
        let log = server.write("switches.log", "");
        let models = server.write("models.json", levels);
        Self {
            spawn: server.agent(PER_MODEL_EFFORT_AGENT, &[&log, &models]),
            log,
        }
    }

    fn switches(&self) -> Vec<String> {
        let log = std::fs::read_to_string(&self.log).expect("log");
        log.lines()
            .filter(|line| !line.is_empty())
            .map(str::to_owned)
            .collect()
    }

    async fn instance(&self, server: &Server, instance_id: &str, version: &str) -> Instance {
        let mut catalog = inspected(version);
        catalog.spawn = Some(self.spawn.clone());
        Instance {
            created: server
                .create(instance_id, json!({ "agentId": "test-agent" }), catalog)
                .await,
        }
    }
}

fn effort_levels(snapshot: &Value) -> String {
    let models = snapshot["models"].as_array().cloned().unwrap_or_default();
    let described: Vec<String> = models
        .iter()
        .map(|model| {
            let levels: Vec<String> = option_descriptors_of(model)
                .iter()
                .filter(|option| option["id"] == "effort" && option["type"] == "select")
                .flat_map(|option| option["options"].as_array().cloned().unwrap_or_default())
                .filter_map(|option| option["id"].as_str().map(str::to_owned))
                .collect();
            format!(
                "{}:{}",
                model["slug"].as_str().unwrap_or_default(),
                levels.join("+")
            )
        })
        .collect();
    described.join(",")
}

async fn refresh_until_effort_levels(instance: &Instance, expected: &str) {
    let reached = instance.changes();
    tokio::join!(
        until(reached, |snapshot| effort_levels(snapshot) == expected),
        instance.refresh(),
    );
}

/// A session's report: the model select plus the current model's own effort levels.
fn live_session(models: &[&str], model: &str, levels: &[&str]) -> Value {
    let choices = |values: &[&str]| -> Vec<Value> {
        values
            .iter()
            .map(|value| json!({ "value": value, "name": value }))
            .collect()
    };
    encode(&normalize_acp_registry_live_configuration(
        &json!([
            {
                "id": "model",
                "name": "Model",
                "category": "model",
                "type": "select",
                "currentValue": model,
                "options": choices(models),
            },
            {
                "id": "effort",
                "name": "Effort",
                "category": "thought_level",
                "type": "select",
                "currentValue": levels[0],
                "options": choices(levels),
            },
        ]),
        None,
        None,
    ))
}

async fn report_until(
    server: &Server,
    instance: &Instance,
    instance_id: &str,
    models: &[&str],
    reports: [(&str, &str); 2],
    expected: &str,
) {
    let changes = instance.changes();
    tokio::join!(
        until(changes, |snapshot| effort_levels(snapshot) == expected),
        async {
            for (model, level) in reports {
                server
                    .coordinator
                    .publish_live_configuration(instance_id, live_session(models, model, &[level]))
                    .await;
            }
        },
    );
}

// driver.test.ts:1411
#[tokio::test]
async fn reads_each_visible_models_own_reasoning_levels_before_its_first_session() {
    let server = Server::new();
    let id = "acpRegistry_discovery";
    *server
        .settings
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = json!({
        "favorites": [{ "provider": id, "model": "fav" }],
        "providerModelPreferences": { id: { "hiddenModels": ["hidden"], "modelOrder": [] } },
    });
    let agent = EffortAgent::new(
        &server,
        r#"{"default":["medium","high"],"plain":null,"other":["low","high"],"hidden":["low"],"fav":["none","max"]}"#,
    );
    let instance = agent.instance(&server, id, "1.0.0").await;

    refresh_until_effort_levels(
        &instance,
        "default:medium+high,plain:,other:low+high,hidden:,fav:none+max",
    )
    .await;
    // Favorites first, hidden models skipped, then the agent's own model restored.
    assert_eq!(agent.switches(), ["fav", "plain", "other", "default"]);

    // What a live session reports for a model outranks what discovery read for it.
    report_until(
        &server,
        &instance,
        id,
        &["default", "plain", "other", "hidden", "fav"],
        [("other", "xhigh"), ("default", "high")],
        "default:high,plain:,other:xhigh,hidden:,fav:none+max",
    )
    .await;
}

// driver.test.ts:1458
#[tokio::test]
async fn reads_every_model_of_a_catalog_larger_than_one_discovery_batch_in_one_refresh() {
    let server = Server::new();
    let id = "acpRegistry_large_catalog";
    let others: Vec<String> = (0..30).map(|index| format!("model-{index}")).collect();
    let mut order = others.clone();
    order.push("opus".to_owned());
    *server
        .settings
        .lock()
        .unwrap_or_else(PoisonError::into_inner) = json!({
        "providerModelPreferences": { id: { "hiddenModels": [], "modelOrder": order } },
    });
    let mut levels = serde_json::Map::new();
    levels.insert("sonnet".to_owned(), json!(["medium"]));
    for slug in &others {
        levels.insert(slug.clone(), json!(["low"]));
    }
    levels.insert("opus".to_owned(), json!(["high", "max"]));
    let agent = EffortAgent::new(&server, &Value::Object(levels).to_string());
    let instance = agent.instance(&server, id, "1.0.0").await;

    let mut expected = vec!["sonnet:medium".to_owned()];
    expected.extend(others.iter().map(|slug| format!("{slug}:low")));
    expected.push("opus:high+max".to_owned());
    refresh_until_effort_levels(&instance, &expected.join(",")).await;
    let mut switches = order;
    switches.push("sonnet".to_owned());
    assert_eq!(agent.switches(), switches);
}

// driver.test.ts:1483
#[tokio::test]
async fn keeps_discovered_reasoning_levels_across_restarts_until_the_agent_updates() {
    let server = Server::new();
    let id = "acpRegistry_persisted";
    let agent = EffortAgent::new(
        &server,
        r#"{"default":["medium","high"],"other":["low","high"]}"#,
    );
    let discovered = "default:medium+high,other:low+high";
    let run = async |version: &str, expected: &str| {
        let instance = agent.instance(&server, id, version).await;
        refresh_until_effort_levels(&instance, expected).await;
        instance
    };
    let close = async |instance: Instance| instance.created.scope.close().await;

    close(run("1.0.0", discovered).await).await;
    assert_eq!(agent.switches(), ["other", "default"]);

    // Reused after a restart; a live session then replaces the stored levels.
    let instance = run("1.0.0", discovered).await;
    report_until(
        &server,
        &instance,
        id,
        &["default", "other"],
        [("other", "xhigh"), ("default", "high")],
        "default:high,other:xhigh",
    )
    .await;
    // The session ends with this instance; only the stored levels remain.
    server.coordinator.clear_live_configuration(id).await;
    close(instance).await;
    assert_eq!(agent.switches(), ["other", "default"]);

    close(run("1.0.0", "default:medium+high,other:xhigh").await).await;
    assert_eq!(agent.switches(), ["other", "default"]);

    // An agent update makes every stored level stale.
    close(run("2.0.0", discovered).await).await;
    assert_eq!(agent.switches(), ["other", "default", "other", "default"]);
}
