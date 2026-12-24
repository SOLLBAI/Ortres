#![allow(dead_code)]

//! Port of `packages/provider-opencode/src/server/status.ts` lines 942–1200 (part 4): the status
//! check of both generations.

use std::sync::Arc;

use futures::future::BoxFuture;
use ortres_shared::js_text::js_trim;
use serde_json::{Map, Value, json};

use super::open_code_release::{
    disabled_probe, mark_open_code_legacy, models_with_custom,
    open_code_commands_to_server_provider_slash_commands, open_code_provider_models,
    open_code_skills_to_server_provider_skills, presentation, server_provider_model, sort_by_name,
    sub_provider_label_for,
};
use super::read_settled_open_code2_catalog::open_code2_ready_message;
use super::{
    ProbePhase, discovery_failure_warning, format_open_code_probe_error,
    open_code_variant_descriptors,
};
use crate::provider_core::server_compatibility::{
    BrokenVersionDetailInput, ProviderCompatibilityLookup, broken_version_detail,
};
use crate::provider_core::server_snapshot_probe::{
    BuildServerProviderInput, ProviderProbeResult, ServerProviderPresentation,
    build_server_provider, compact_slash_command,
};
use crate::provider_opencode::server_open_code_runtime::OpenCodeRuntimeError;
use crate::provider_opencode::server_open_code_runtime::resolve_open_code_variant::{
    CreateOpenCodeSdkClientInput, OpenCodeRuntime,
};
use crate::provider_opencode::server_open_code_runtime::squashed::{
    ConnectToOpenCodeServerInput, OpenCodeServerConnection,
};
use crate::provider_opencode::server_open_code_runtime_environment::ProcessEnv;
use crate::provider_opencode::server_open_code_runtime_inventory::OpenCodeInventory;
use crate::provider_opencode::server_open_code_server_owner::{OpenCodeServerOwner, TreeError};
use crate::provider_opencode::server_open_code2_catalog::OpenCode2Model;
use crate::provider_opencode::server_version_probe::{
    OpenCodeRuntimeError as ProbeRuntimeError, ProbedOpenCode,
};
use crate::provider_opencode::settings::OpenCodeSettings;
use crate::provider_options::ModelCapabilities;

/// `OPENCODE_2_PRESENTATION`. OpenCode has no reviewer; Auto asks like Supervised.
fn open_code2_presentation() -> ServerProviderPresentation {
    ServerProviderPresentation {
        show_interaction_mode_toggle: Some(true),
        supported_runtime_modes: Some(vec![
            "approval-required",
            "auto-accept-edits",
            "auto",
            "full-access",
        ]),
        ..presentation()
    }
}

/// `openCode2ProviderModels`.
pub fn open_code2_provider_models(
    custom_models: &[Value],
    catalog: &[OpenCode2Model],
) -> Vec<Value> {
    let entries = catalog
        .iter()
        .map(|model| {
            let variants: Vec<&str> = model.variants.iter().map(String::as_str).collect();
            let capabilities = ModelCapabilities {
                option_descriptors: Some(open_code_variant_descriptors(
                    model.provider_id(),
                    &variants,
                )),
            };
            let row = server_provider_model(
                format!("{}/{}", model.provider_id(), model.id()),
                &model.name,
                sub_provider_label_for(model),
                json!(capabilities),
            );
            (row, model.release.clone())
        })
        .collect();
    let mut models = mark_open_code_legacy(entries);
    sort_by_name(&mut models);
    models_with_custom(models, custom_models)
}

pub type ConnectToOpenCodeServerFn = Arc<
    dyn Fn(
            ConnectToOpenCodeServerInput,
        ) -> BoxFuture<'static, Result<OpenCodeServerConnection, OpenCodeRuntimeError>>
        + Send
        + Sync,
>;

pub type LoadOpenCodeInventoryFn = Arc<
    dyn Fn(
            CreateOpenCodeSdkClientInput,
        ) -> BoxFuture<'static, Result<OpenCodeInventory, OpenCodeRuntimeError>>
        + Send
        + Sync,
>;

/// The services of `checkOpenCodeProviderStatus`.
#[derive(Clone)]
pub struct OpenCodeStatusServices {
    pub connect_to_open_code_server: ConnectToOpenCodeServerFn,
    /// `loadOpenCodeInventory` with the client `createOpenCodeSdkClient` makes for the input.
    pub load_open_code_inventory: LoadOpenCodeInventoryFn,
    pub server_owner: Arc<OpenCodeServerOwner>,
    pub compatibility: Arc<ProviderCompatibilityLookup>,
    pub log_warning: Arc<dyn Fn(&str) + Send + Sync>,
}

impl OpenCodeStatusServices {
    pub fn new(
        runtime: Arc<OpenCodeRuntime>,
        server_owner: Arc<OpenCodeServerOwner>,
        compatibility: Arc<ProviderCompatibilityLookup>,
    ) -> Self {
        let connector = Arc::clone(&runtime);
        Self {
            connect_to_open_code_server: Arc::new(move |input| {
                let connector = Arc::clone(&connector);
                Box::pin(async move { connector.connect_to_open_code_server(&input).await })
            }),
            load_open_code_inventory: Arc::new(move |input| {
                let runtime = Arc::clone(&runtime);
                Box::pin(async move {
                    let client = runtime.create_open_code_sdk_client(&input);
                    runtime.load_open_code_inventory(&client).await
                })
            }),
            server_owner,
            compatibility,
            log_warning: Arc::new(|warning| eprintln!("{warning}")),
        }
    }
}

/// The input of `checkOpenCodeProviderStatus`.
pub struct CheckOpenCodeProviderStatusInput<'a> {
    pub settings: &'a OpenCodeSettings,
    pub cwd: &'a str,
    pub environment: Option<&'a ProcessEnv>,
    /// `DateTime.now`, ISO 8601.
    pub checked_at: &'a str,
}

struct Check<'a> {
    input: CheckOpenCodeProviderStatusInput<'a>,
    services: &'a OpenCodeStatusServices,
    is_external_server: bool,
}

type Draft = Map<String, Value>;

/// An error's text and the text of what caused it.
fn cause_text(detail: &str, cause: Option<&str>) -> String {
    match cause.filter(|cause| *cause != detail) {
        Some(cause) => format!("{detail}: {cause}"),
        None => detail.to_owned(),
    }
}

/// `checkOpenCodeProviderStatus`: a `ServerProviderDraft`. `load_open_code2_models` runs only for
/// a 2.x runtime.
pub async fn check_open_code_provider_status(
    input: CheckOpenCodeProviderStatusInput<'_>,
    services: &OpenCodeStatusServices,
    probe_runtime: impl Future<Output = Result<ProbedOpenCode, ProbeRuntimeError>>,
    load_open_code2_models: impl Future<Output = Result<Vec<OpenCode2Model>, OpenCodeRuntimeError>>,
) -> Draft {
    let check = Check {
        is_external_server: !js_trim(&input.settings.server_url).is_empty(),
        input,
        services,
    };
    if !check.input.settings.enabled {
        return check.without_models(disabled_probe(check.input.settings));
    }
    let probed = match probe_runtime.await {
        Ok(probed) => probed,
        Err(error) => {
            let cause = cause_text(&error.detail, error.cause.as_deref());
            check.log("version", None, Some(&cause));
            return check.fallback(&error.detail, None, ProbePhase::Version);
        }
    };
    if probed.generation == "v2" {
        return check
            .open_code2(&probed.version, load_open_code2_models.await)
            .await;
    }
    if let Some(refused) = check.refuse_broken(&probed.version) {
        return refused;
    }
    let mut draft = check.open_code1(&probed.version).await;
    if !check.is_external_server {
        draft.insert("installedVersion".to_owned(), json!(probed.version));
    }
    draft
}

impl Check<'_> {
    fn log(&self, phase: &str, version: Option<&str>, cause: Option<&str>) {
        let warning = discovery_failure_warning(phase, self.is_external_server, version, cause);
        (self.services.log_warning)(&warning);
    }

    fn draft(
        &self,
        presentation: ServerProviderPresentation,
        models: Vec<Value>,
        slash_commands: Vec<Value>,
        probe: ProviderProbeResult,
    ) -> Draft {
        build_server_provider(BuildServerProviderInput {
            driver: None,
            presentation,
            enabled: self.input.settings.enabled,
            checked_at: self.input.checked_at,
            models,
            slash_commands,
            probe,
        })
    }

    fn custom_models(&self) -> Vec<Value> {
        models_with_custom(Vec::new(), &self.input.settings.custom_models)
    }

    fn without_models(&self, probe: ProviderProbeResult) -> Draft {
        self.draft(presentation(), self.custom_models(), Vec::new(), probe)
    }

    fn fallback(&self, detail: &str, version: Option<&str>, phase: ProbePhase) -> Draft {
        let failure = format_open_code_probe_error(
            Some(detail),
            self.is_external_server,
            phase,
            &self.input.settings.server_url,
        );
        let auth = if failure.unauthenticated {
            "unauthenticated"
        } else {
            "unknown"
        };
        self.without_models(ProviderProbeResult {
            installed: failure.installed,
            version: version.map(str::to_owned),
            status: "error",
            auth: json!({ "status": auth }),
            message: Some(failure.message),
            usage_limits: None,
        })
    }

    /// `refuseBroken`.
    fn refuse_broken(&self, version: &str) -> Option<Draft> {
        let broken = broken_version_detail(BrokenVersionDetailInput {
            name: "OpenCode".to_owned(),
            version: version.to_owned(),
            advisory: (self.services.compatibility)("opencode", version),
            action: None,
        })?;
        Some(self.without_models(ProviderProbeResult {
            installed: true,
            version: Some(version.to_owned()),
            status: "error",
            auth: json!({ "status": "unknown" }),
            message: Some(broken),
            usage_limits: None,
        }))
    }

    /// `checkOpenCode2`.
    async fn open_code2(
        &self,
        version: &str,
        loaded: Result<Vec<OpenCode2Model>, OpenCodeRuntimeError>,
    ) -> Draft {
        let (models, status, message) = match loaded {
            Err(error) => {
                let cause = cause_text(&error.detail, error.cause.as_deref());
                self.log("models", Some(version), Some(&cause));
                (
                    self.custom_models(),
                    "error",
                    "OpenCode could not load its model list.".to_owned(),
                )
            }
            Ok(catalog) => {
                let (status, message) = if catalog.is_empty() {
                    self.log("models", Some(version), None);
                    let message = "OpenCode 2 is running, but it did not list any models yet.";
                    ("warning", message.to_owned())
                } else {
                    ("ready", open_code2_ready_message(version, catalog.len()))
                };
                let custom_models = &self.input.settings.custom_models;
                let models = open_code2_provider_models(custom_models, &catalog);
                (models, status, message)
            }
        };
        let auth = if status == "ready" {
            "authenticated"
        } else {
            "unknown"
        };
        self.draft(
            open_code2_presentation(),
            models,
            vec![compact_slash_command()],
            ProviderProbeResult {
                installed: true,
                version: Some(version.to_owned()),
                status,
                auth: json!({ "status": auth }),
                message: Some(message),
                usage_limits: None,
            },
        )
    }

    /// The version of the server that answered, and its inventory.
    async fn read_inventory(
        &self,
        probed_version: &str,
    ) -> (String, Result<OpenCodeInventory, OpenCodeRuntimeError>) {
        let load = |url: String, server_password: Option<String>| {
            (self.services.load_open_code_inventory)(CreateOpenCodeSdkClientInput {
                base_url: url,
                directory: self.input.cwd.to_owned(),
                server_password,
            })
        };
        if self.is_external_server {
            let settings = self.input.settings;
            let connection =
                (self.services.connect_to_open_code_server)(ConnectToOpenCodeServerInput {
                    binary_path: settings.binary_path.clone(),
                    directory: self.input.cwd.to_owned(),
                    server_url: Some(settings.server_url.clone()),
                    // `settingsSecretLiteral`: a reference that is not resolved is no password.
                    server_password: settings
                        .server_password
                        .as_str()
                        .filter(|password| !password.is_empty())
                        .map(str::to_owned),
                    environment: self.input.environment.cloned(),
                    ..ConnectToOpenCodeServerInput::default()
                });
            return match connection.await {
                Ok(server) => {
                    let inventory = load(server.url, server.server_password).await;
                    (server.version, inventory)
                }
                Err(error) => (probed_version.to_owned(), Err(error)),
            };
        }
        let lent = self
            .services
            .server_owner
            .with_server(|server| async move {
                let inventory = load(server.url, server.server_password).await;
                Ok::<_, std::convert::Infallible>((server.version, inventory))
            })
            .await;
        match lent {
            Ok(read) => read,
            Err(TreeError::Runtime(error)) => (probed_version.to_owned(), Err(error)),
            Err(TreeError::Use(never)) => match never {},
        }
    }

    async fn open_code1(&self, probed_version: &str) -> Draft {
        let (version, inventory) = self.read_inventory(probed_version).await;
        // The server that answered can differ from the CLI the probe ran.
        if version != probed_version
            && let Some(refused) = self.refuse_broken(&version)
        {
            return refused;
        }
        let inventory = match inventory {
            Ok(inventory) => inventory,
            Err(error) => {
                let cause = cause_text(&error.detail, error.cause.as_deref());
                self.log("inventory", Some(&version), Some(&cause));
                return self.fallback(&error.detail, Some(&version), ProbePhase::Inventory);
            }
        };
        let catalog_models =
            open_code_provider_models(&self.input.settings.custom_models, &inventory);
        let connected_count = inventory.provider_list["connected"]
            .as_array()
            .map_or(0, Vec::len);
        let catalog_ready = connected_count > 0 && catalog_models.is_some();
        if connected_count > 0 && catalog_models.is_none() {
            self.log("inventory", Some(&version), None);
        }
        let message = match (connected_count, catalog_ready, self.is_external_server) {
            (0, _, true) => "Connected to the configured OpenCode server, but it did not report any connected upstream providers.".to_owned(),
            (0, _, false) => {
                "OpenCode is available, but it did not report any connected upstream providers."
                    .to_owned()
            }
            (_, false, _) => {
                "OpenCode upstream providers are connected, but it did not list any models yet."
                    .to_owned()
            }
            (count, true, external) => format!(
                "{count} upstream provider{} connected through {}.",
                if count == 1 { "" } else { "s" },
                if external {
                    "the configured OpenCode server"
                } else {
                    "OpenCode"
                }
            ),
        };
        let (status, auth) = if catalog_ready {
            ("ready", "authenticated")
        } else {
            ("warning", "unknown")
        };
        let mut draft = self.draft(
            presentation(),
            catalog_models.unwrap_or_else(|| self.custom_models()),
            open_code_commands_to_server_provider_slash_commands(inventory.commands.as_deref()),
            ProviderProbeResult {
                installed: true,
                version: Some(version),
                status,
                auth: json!({ "status": auth, "type": "opencode" }),
                message: Some(message),
                usage_limits: None,
            },
        );
        draft.insert(
            "skills".to_owned(),
            json!(open_code_skills_to_server_provider_skills(
                &inventory.skills
            )),
        );
        draft
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::collections::HashMap;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use ortres_shared::date_parse::date_parse;
    use pretty_assertions::assert_eq;

    use super::super::open_code_release::tests::model as named_model;
    use super::*;
    use crate::provider_core::server_compatibility::CompatibilityAdvisory;
    use crate::provider_opencode::server_open_code_server_owner::{
        OpenCodeServerOwnerInput, OpenCodeServerProcess,
    };
    use crate::provider_opencode::server_v2_open_code2_client::basic_authorization;
    use crate::provider_opencode::server_version_probe::{
        HttpGetFn, RunCommandFn, probe_open_code_runtime,
    };
    use crate::provider_options::DEFAULT_VARIANT_CHOICE_ID;

    /// `(status, content type, body)`, as `HttpGetFn` answers.
    type Recorded = (u16, Option<&'static str>, &'static str);

    // probeResponses.fixture.ts
    const SPA_HTML: Recorded = (
        200,
        Some("text/html"),
        "<!doctype html>\n<html lang=\"en\" style=\"background-color: var(--v2-background-bg-deep, #fafafa)\">\n",
    );
    const OPENCODE_1_RESPONSES: [Recorded; 3] = [
        SPA_HTML,
        (
            200,
            Some("application/json"),
            r#"{"healthy":true,"version":"1.18.32"}"#,
        ),
        (401, None, ""),
    ];
    const OPENCODE_2_RESPONSES: [Recorded; 3] = [
        (
            200,
            Some("application/json"),
            r#"{"version":"2.0.18","pid":2393556,"urls":["http://127.0.0.1:48771"],"paths":{"tmp":"/tmp/opencode"}}"#,
        ),
        SPA_HTML,
        (
            401,
            Some("application/json"),
            r#"{"_tag":"UnauthorizedError","message":"Authentication required"}"#,
        ),
    ];

    /// `replayOpenCodeServer`; `responses` are those of `/api/info`, `/global/health` and any
    /// rejected request.
    fn replay(responses: [Recorded; 3], password: &str) -> HttpGetFn {
        let expected = (!password.is_empty()).then(|| basic_authorization(password));
        Arc::new(move |url, authorization| {
            let [info, health, unauthorized] = responses;
            let (status, content_type, body) = if authorization != expected {
                unauthorized
            } else if url.ends_with("/api/info") {
                info
            } else if url.ends_with("/global/health") {
                health
            } else {
                unauthorized
            };
            let response = (status, content_type.map(str::to_owned), body.to_owned());
            Box::pin(async move { Ok(response) })
        })
    }

    struct Harness {
        settings: OpenCodeSettings,
        version_stdout: Result<&'static str, &'static str>,
        inventory: Result<Value, &'static str>,
        connection_error: Option<String>,
        server: HttpGetFn,
        open_code2_models: Result<Vec<OpenCode2Model>, OpenCodeRuntimeError>,
        broken: bool,
        starts: Arc<AtomicUsize>,
        closes: Arc<AtomicUsize>,
        clients: Arc<AtomicUsize>,
        warnings: Arc<Mutex<Vec<String>>>,
    }

    fn settings(server_url: &str, server_password: &str) -> OpenCodeSettings {
        OpenCodeSettings {
            enabled: true,
            server_url: server_url.to_owned(),
            server_password: json!(server_password),
            ..OpenCodeSettings::default()
        }
    }

    fn harness(settings: OpenCodeSettings) -> Harness {
        let password = settings.server_password.as_str().unwrap().to_owned();
        Harness {
            settings,
            version_stdout: Ok("opencode 1.14.19\n"),
            inventory: Ok(json!({ "providerList": { "connected": [], "all": [] } })),
            connection_error: None,
            server: replay(OPENCODE_1_RESPONSES, &password),
            open_code2_models: Ok(Vec::new()),
            broken: false,
            starts: Arc::default(),
            closes: Arc::default(),
            clients: Arc::default(),
            warnings: Arc::default(),
        }
    }

    impl Harness {
        fn owner(&self) -> Arc<OpenCodeServerOwner> {
            let (starts, closes) = (Arc::clone(&self.starts), Arc::clone(&self.closes));
            Arc::new(OpenCodeServerOwner::make(
                OpenCodeServerOwnerInput {
                    binary_path: "opencode".to_owned(),
                    directory: "/work".to_owned(),
                    server_password: None,
                    environment: Some(ProcessEnv::new()),
                    prepare_environment: None,
                    environment_key: None,
                    verify: None,
                },
                Arc::new(move |_, _, server_password, _, _| {
                    starts.fetch_add(1, Ordering::SeqCst);
                    Box::pin(async {
                        Ok(OpenCodeServerProcess {
                            url: "http://127.0.0.1:4301".to_owned(),
                            server_password,
                            version: "1.14.19".to_owned(),
                        })
                    })
                }),
                Arc::new(|_| Box::pin(std::future::pending())),
                Arc::new(|_| Box::pin(async { true })),
                Arc::new(move |_| {
                    closes.fetch_add(1, Ordering::SeqCst);
                    Box::pin(async {})
                }),
            ))
        }

        fn services(&self, server_owner: Arc<OpenCodeServerOwner>) -> OpenCodeStatusServices {
            let connection_error = self.connection_error.clone();
            let inventory = self.inventory.clone();
            let clients = Arc::clone(&self.clients);
            let warnings = Arc::clone(&self.warnings);
            let broken = self.broken;
            OpenCodeStatusServices {
                connect_to_open_code_server: Arc::new(move |input| {
                    let result = match &connection_error {
                        Some(message) => Err(OpenCodeRuntimeError::new("global.health", message)),
                        None => Ok(OpenCodeServerConnection {
                            url: input.server_url.unwrap(),
                            server_password: input.server_password,
                            version: "1.14.19".to_owned(),
                            server: None,
                            external: true,
                        }),
                    };
                    Box::pin(async move { result })
                }),
                load_open_code_inventory: Arc::new(move |_| {
                    clients.fetch_add(1, Ordering::SeqCst);
                    let rows = |value: &Value| value.as_array().cloned().unwrap_or_default();
                    let result = match &inventory {
                        Ok(inventory) => Ok(OpenCodeInventory {
                            provider_list: inventory["providerList"].clone(),
                            agents: rows(&inventory["agents"]),
                            skills: rows(&inventory["skills"]),
                            commands: None,
                        }),
                        Err(message) => {
                            Err(OpenCodeRuntimeError::new("loadOpenCodeInventory", *message))
                        }
                    };
                    Box::pin(async move { result })
                }),
                server_owner,
                compatibility: Arc::new(move |_, _| {
                    broken.then(|| CompatibilityAdvisory {
                        status: "broken".to_owned(),
                        recommended_version: None,
                        recommended_range: Some(">=2.0.18".to_owned()),
                    })
                }),
                log_warning: Arc::new(move |warning| {
                    warnings.lock().unwrap().push(warning.to_owned());
                }),
            }
        }

        async fn check_with(&self, server_owner: Arc<OpenCodeServerOwner>) -> Draft {
            let stdout = self.version_stdout;
            let run_command: RunCommandFn = Arc::new(move |_, _, _| {
                Box::pin(async move { stdout.map(str::to_owned).map_err(str::to_owned) })
            });
            let no_environment = HashMap::new();
            let probe = probe_open_code_runtime(
                &run_command,
                &self.server,
                &self.settings.binary_path,
                &self.settings.server_url,
                self.settings.server_password.as_str().unwrap(),
                &no_environment,
            );
            let input = CheckOpenCodeProviderStatusInput {
                settings: &self.settings,
                cwd: "/work",
                environment: None,
                checked_at: "2026-01-01T00:00:00.000Z",
            };
            let models = self.open_code2_models.clone();
            let services = self.services(server_owner);
            check_open_code_provider_status(input, &services, probe, async { models }).await
        }

        async fn check(&self) -> Draft {
            let owner = self.owner();
            let draft = self.check_with(Arc::clone(&owner)).await;
            owner.close_owner().await;
            draft
        }

        fn clients(&self) -> usize {
            self.clients.load(Ordering::SeqCst)
        }
    }

    fn slugs(draft: &Draft) -> Vec<&str> {
        let models = draft["models"].as_array().unwrap();
        models
            .iter()
            .map(|model| model["slug"].as_str().unwrap())
            .collect()
    }

    fn descriptor<'a>(draft: &'a Draft, slug: &str, id: &str) -> &'a Value {
        let find = |rows: &'a Value, key: &str, value: &str| {
            let mut rows = rows.as_array().unwrap().iter();
            rows.find(|row| row[key] == value).unwrap()
        };
        let model = find(&draft["models"], "slug", slug);
        find(&model["capabilities"]["optionDescriptors"], "id", id)
    }

    fn option_ids(descriptor: &Value) -> Vec<&str> {
        let options = descriptor["options"].as_array().unwrap();
        options
            .iter()
            .map(|option| option["id"].as_str().unwrap())
            .collect()
    }

    fn option<'a>(descriptor: &'a Value, key: &str, value: &Value) -> &'a Value {
        let mut options = descriptor["options"].as_array().unwrap().iter();
        options.find(|option| option[key] == *value).unwrap()
    }

    fn providers(id: &str, name: &str, models: Value) -> Value {
        json!({ "connected": [id], "all": [{ "id": id, "name": name, "models": models }] })
    }

    fn primary_agents() -> Value {
        json!([
            { "name": "build", "hidden": false, "mode": "primary" },
            { "name": "plan", "hidden": false, "mode": "primary" },
        ])
    }

    // status.test.ts:542
    #[tokio::test]
    async fn records_discovery_failures_without_the_password() {
        for failure in ["version", "inventory", "models", "empty-v1", "empty-v2"] {
            let reset = "discovery connection reset";
            let mut harness = harness(settings("", "private-password"));
            let v2 = failure == "models" || failure == "empty-v2";
            match failure {
                "version" => harness.version_stdout = Err(reset),
                "inventory" => harness.inventory = Err(reset),
                "empty-v1" => {
                    harness.inventory =
                        Ok(json!({ "providerList": providers("openai", "OpenAI", json!({})) }));
                }
                _ => harness.version_stdout = Ok("opencode v2.0.18\n"),
            }
            if failure == "models" {
                let error =
                    OpenCodeRuntimeError::with_cause("model.list", "model list failed", reset);
                harness.open_code2_models = Err(error);
            }
            harness.check().await;

            let warnings = harness.warnings.lock().unwrap();
            let [warning] = &warnings[..] else {
                panic!("{failure}: {warnings:?}");
            };
            let empty = failure.starts_with("empty");
            let phase = match (empty, v2) {
                (true, true) => "models",
                (true, false) => "inventory",
                (false, _) => failure,
            };
            let outcome = if empty { "empty" } else { "failed" };
            assert!(
                warning.starts_with(&format!(
                    "OpenCode discovery failed provider=opencode phase={phase} outcome={outcome} serverMode=managed"
                )),
                "{warning}"
            );
            assert_eq!(warning.contains(reset), !empty, "{warning}");
            assert!(!warning.contains("private-password"));
        }
    }

    // status.test.ts:619
    #[tokio::test]
    async fn keeps_an_empty_legacy_catalog_retryable_until_connected_providers_list_models() {
        let mut harness = harness(settings("", ""));
        harness.inventory = Ok(json!({ "providerList": providers("openai", "OpenAI", json!({})) }));
        let empty = harness.check().await;
        assert_eq!(empty["status"], "warning");
        assert_eq!(empty["auth"]["status"], "unknown");
        assert_eq!(empty["models"], json!([]));

        let models = json!({ "gpt-5.4": { "id": "gpt-5.4", "name": "GPT-5.4", "variants": {} } });
        harness.inventory = Ok(json!({ "providerList": providers("openai", "OpenAI", models) }));
        let ready = harness.check().await;
        assert_eq!(ready["status"], "ready");
        assert_eq!(ready["auth"]["status"], "authenticated");
        assert_eq!(slugs(&ready), ["openai/gpt-5.4"]);
        assert_eq!(
            ready["message"],
            "1 upstream provider connected through OpenCode."
        );
    }

    // status.test.ts:646
    #[tokio::test]
    async fn emits_variant_defaults_so_the_trait_picker_can_resolve_a_visible_selection() {
        let mut harness = harness(settings("", ""));
        let variants = json!({ "none": {}, "low": {}, "medium": {}, "high": {}, "xhigh": {} });
        let models =
            json!({ "gpt-5.4": { "id": "gpt-5.4", "name": "GPT-5.4", "variants": variants } });
        harness.inventory = Ok(json!({
            "providerList": providers("openai", "OpenAI", models),
            "agents": primary_agents(),
        }));
        let snapshot = harness.check().await;
        let variant = descriptor(&snapshot, "openai/gpt-5.4", "variant");
        assert_eq!(option(variant, "isDefault", &json!(true))["id"], "medium");
        assert_eq!(
            option(variant, "id", &json!("xhigh"))["label"],
            "Extra High"
        );
        let agent = descriptor(&snapshot, "openai/gpt-5.4", "agent");
        assert_eq!(option(agent, "isDefault", &json!(true))["id"], "build");
    }

    // status.test.ts:705
    #[tokio::test]
    async fn offers_a_default_reasoning_choice_for_a_model_with_no_inferable_default() {
        for version_stdout in ["opencode 1.14.19\n", "opencode v2.0.18\n"] {
            let variants = ["low", "medium", "high"];
            let mut harness = harness(settings("", ""));
            harness.version_stdout = Ok(version_stdout);
            let models = json!({ "acme-chat": {
                "id": "acme-chat",
                "name": "Acme Chat",
                "variants": { "low": {}, "medium": {}, "high": {} },
            } });
            harness.inventory = Ok(json!({ "providerList": providers("acme", "Acme", models) }));
            harness.open_code2_models = Ok(vec![named_model(
                "acme",
                "acme-chat",
                "Acme Chat",
                &variants,
            )]);
            let snapshot = harness.check().await;
            let variant = descriptor(&snapshot, "acme/acme-chat", "variant");
            let default = json!(DEFAULT_VARIANT_CHOICE_ID);
            assert_eq!(
                option(variant, "id", &default),
                &json!({ "id": default, "label": "Default" })
            );
            assert_eq!(variant["currentValue"], default);
            assert_eq!(option_ids(variant)[1..], variants);
        }
    }

    // status.test.ts:767
    #[tokio::test]
    async fn keeps_agent_without_inventing_reasoning_for_models_with_no_variants() {
        let mut harness = harness(settings("", ""));
        let models = json!({
            "big-pickle": { "id": "big-pickle", "name": "Big Pickle", "variants": {} },
            "glm-5": { "id": "glm-5", "name": "GLM-5" },
        });
        harness.inventory = Ok(json!({
            "providerList": providers("opencode", "OpenCode Zen", models),
            "agents": primary_agents(),
        }));
        let snapshot = harness.check().await;
        assert_eq!(slugs(&snapshot), ["opencode/big-pickle", "opencode/glm-5"]);
        for model in snapshot["models"].as_array().unwrap() {
            assert_eq!(
                model["capabilities"]["optionDescriptors"],
                json!([{
                    "id": "agent",
                    "label": "Agent",
                    "type": "select",
                    "options": [
                        { "id": "build", "label": "Build", "isDefault": true },
                        { "id": "plan", "label": "Plan" },
                    ],
                    "currentValue": "build",
                }])
            );
        }
    }

    // status.test.ts:813
    #[tokio::test]
    async fn includes_open_code_skills_in_the_provider_snapshot() {
        let mut harness = harness(settings("", ""));
        let models = json!({ "gpt-5.4": { "id": "gpt-5.4", "name": "GPT-5.4", "variants": {} } });
        let path = |name: &str| format!("/Users/test/.agents/skills/{name}/SKILL.md");
        let skill = |name: &str, description: &str, location: String| json!({ "name": name, "description": description, "location": location });
        let (review, triage) = ("openclaw-review", "openclaw-triage");
        let changes = "Review OpenClaw workflow changes.";
        let issues = "Triage OpenClaw routing issues.";
        harness.inventory = Ok(json!({
            "providerList": providers("openai", "OpenAI", models),
            "skills": [
                skill(review, changes, path(review)),
                skill(triage, issues, path(triage)),
                skill("missing-location", "This incomplete SDK row should be skipped.", String::new()),
            ],
        }));
        let row = |name: &str, description: &str| {
            json!({
                "name": name,
                "path": path(name),
                "enabled": true,
                "description": description,
                "shortDescription": description,
            })
        };
        assert_eq!(
            harness.check().await["skills"],
            json!([row(review, changes), row(triage, issues)])
        );
    }

    // status.test.ts:880
    #[tokio::test]
    async fn reports_the_upgraded_cli_without_restarting_a_borrowed_server() {
        let mut harness = harness(settings("", ""));
        harness.version_stdout = Ok("opencode 1.14.20\n");
        let owner = harness.owner();
        let snapshot = owner
            .with_server(|_| async { Ok::<_, ()>(harness.check_with(Arc::clone(&owner)).await) })
            .await
            .unwrap();
        assert_eq!(snapshot["version"], "1.14.19");
        assert_eq!(snapshot["installedVersion"], "1.14.20");
        assert_eq!(harness.starts.load(Ordering::SeqCst), 1);
        assert_eq!(harness.closes.load(Ordering::SeqCst), 0);
        owner.close_owner().await;
    }

    // status.test.ts:912
    #[tokio::test]
    async fn lists_a_local_open_code_2_binarys_models_never_via_1x() {
        let mut harness = harness(settings("", ""));
        harness.version_stdout = Ok("opencode v2.0.18\n");
        harness.open_code2_models = Ok(vec![
            named_model("opencode", "big-pickle", "Big Pickle", &[]),
            named_model(
                "opencode",
                "space-bunny-free",
                "Space Bunny Free",
                &["low", "medium", "high", "xhigh"],
            ),
            named_model(
                "opencode-go",
                "deepseek-v4.1-flash",
                "DeepSeek V4.1 Flash",
                &["low", "high", "max"],
            ),
        ]);
        let snapshot = harness.check().await;
        assert_eq!(snapshot["status"], "ready");
        assert_eq!(snapshot["version"], "2.0.18");
        assert!(!snapshot.contains_key("installedVersion"));
        assert_eq!(
            snapshot["supportedRuntimeModes"],
            json!([
                "approval-required",
                "auto-accept-edits",
                "auto",
                "full-access"
            ])
        );
        assert_eq!(snapshot["showInteractionModeToggle"], true);
        assert_eq!(snapshot["slashCommands"], json!([compact_slash_command()]));
        assert_eq!(
            slugs(&snapshot),
            [
                "opencode/big-pickle",
                "opencode-go/deepseek-v4.1-flash",
                "opencode/space-bunny-free"
            ]
        );
        let variant = descriptor(&snapshot, "opencode/space-bunny-free", "variant");
        assert_eq!(option_ids(variant), ["low", "medium", "high", "xhigh"]);
        assert_eq!(
            option(variant, "id", &json!("xhigh"))["label"],
            "Extra High"
        );
        let go_variant = descriptor(&snapshot, "opencode-go/deepseek-v4.1-flash", "variant");
        assert_eq!(option_ids(go_variant), ["low", "high", "max"]);
        assert!(option_ids(go_variant).contains(&go_variant["currentValue"].as_str().unwrap()));
        assert_eq!(harness.clients(), 0);
    }

    // status.test.ts:983
    #[tokio::test]
    async fn marks_older_releases_of_a_family_and_deprecated_models_as_legacy() {
        type Release = (
            &'static str,
            &'static str,
            Option<&'static str>,
            &'static str,
            &'static str,
            Option<(f64, f64)>,
        );
        const ACTIVE: &str = "active";
        let releases: [Release; 14] = [
            (
                "opencode",
                "opus-4-5",
                Some("claude-opus"),
                "2025-11-24",
                ACTIVE,
                None,
            ),
            (
                "opencode",
                "opus-5-5",
                Some("claude-opus"),
                "2026-09-22",
                ACTIVE,
                None,
            ),
            (
                "opencode",
                "opus-preview",
                Some("claude-opus"),
                "2026-10-01",
                "deprecated",
                None,
            ),
            (
                "opencode",
                "flash",
                Some("flash"),
                "2026-09-10",
                ACTIVE,
                None,
            ),
            (
                "opencode",
                "flash-free",
                Some("flash"),
                "2026-09-10",
                ACTIVE,
                None,
            ),
            ("opencode", "big-pickle", None, "2025-10-17", ACTIVE, None),
            (
                "openrouter",
                "opus-4-5",
                Some("claude-opus"),
                "2025-11-24",
                ACTIVE,
                None,
            ),
            (
                "opencode",
                "gemini-4-argon",
                Some("gemini"),
                "2026-10-13",
                ACTIVE,
                Some((2.0, 10.0)),
            ),
            (
                "opencode",
                "gemini-4-carbon",
                Some("gemini"),
                "2026-11-10",
                ACTIVE,
                Some((2.0, 10.0)),
            ),
            (
                "opencode",
                "gemini-4-hydrogen",
                Some("gemini"),
                "2026-11-12",
                ACTIVE,
                Some((1.5, 7.5)),
            ),
            (
                "opencode",
                "muse-wonder-1.0",
                Some("muse"),
                "2026-10-12",
                ACTIVE,
                Some((4.0, 20.0)),
            ),
            (
                "opencode",
                "muse-ember-1.0",
                Some("muse"),
                "2026-11-09",
                ACTIVE,
                Some((0.1, 0.5)),
            ),
            (
                "opencode",
                "llama-3.1-8b",
                Some("llama"),
                "2026-07-23",
                ACTIVE,
                Some((0.05, 0.08)),
            ),
            (
                "opencode",
                "llama-3.3-70b",
                Some("llama"),
                "2026-12-06",
                ACTIVE,
                Some((0.6, 0.8)),
            ),
        ];
        let legacy = |draft: &Draft| {
            let models = draft["models"].as_array().unwrap();
            let mut slugs: Vec<String> = models
                .iter()
                .filter(|model| model["isLegacy"] == true)
                .map(|model| model["slug"].as_str().unwrap().to_owned())
                .collect();
            slugs.sort();
            slugs
        };
        // One OpenCode `family` can hold several model sizes: Carbon replaces Argon at its price,
        // while Hydrogen, Wonder, Ember and the 8b and 70b Llamas are other sizes.
        let expected = [
            "opencode/gemini-4-argon",
            "opencode/opus-4-5",
            "opencode/opus-preview",
        ];

        let provider = |provider_id: &str| {
            let models: Map<String, Value> = releases
                .iter()
                .filter(|release| release.0 == provider_id)
                .map(|(_, id, family, release_date, status, cost)| {
                    let mut model = json!({
                        "id": id,
                        "name": id,
                        "release_date": release_date,
                        "status": status,
                        "variants": {},
                    });
                    if let Some(family) = family {
                        model["family"] = json!(family);
                    }
                    if let Some((input, output)) = cost {
                        model["cost"] = json!({ "input": input, "output": output });
                    }
                    ((*id).to_owned(), model)
                })
                .collect();
            json!({ "id": provider_id, "name": provider_id, "models": models })
        };
        let mut harness = harness(settings("", ""));
        harness.inventory = Ok(json!({ "providerList": {
            "connected": ["opencode", "openrouter"],
            "all": [provider("opencode"), provider("openrouter")],
        } }));
        assert_eq!(legacy(&harness.check().await), expected);

        harness.version_stdout = Ok("opencode v2.0.18\n");
        harness.open_code2_models = Ok(releases
            .iter()
            .map(|(provider_id, id, family, release_date, status, cost)| {
                let mut model = named_model(provider_id, id, id, &[]);
                model.release.family = family.map(str::to_owned);
                model.release.released = date_parse(release_date);
                model.release.deprecated = Some(*status == "deprecated");
                model.release.price = cost.map(|(input, output)| format!("{input}/{output}"));
                model
            })
            .collect());
        assert_eq!(legacy(&harness.check().await), expected);
    }

    // status.test.ts:1067
    #[tokio::test]
    async fn reports_a_failed_open_code_2_model_list_without_the_servers_response() {
        let mut harness = harness(settings("", ""));
        harness.version_stdout = Ok("opencode v2.0.18\n");
        harness.open_code2_models = Err(OpenCodeRuntimeError::new(
            "model.list",
            r#"status=500 body={"token":"leaked-response-body"}"#,
        ));
        let snapshot = harness.check().await;
        assert_eq!(snapshot["status"], "error");
        assert_eq!(
            snapshot["message"],
            "OpenCode could not load its model list."
        );
        assert_eq!(snapshot["slashCommands"], json!([compact_slash_command()]));
    }

    // status.test.ts:1092
    #[tokio::test]
    async fn reports_local_model_inventory_failures_without_treating_them_as_empty() {
        let mut harness = harness(settings("", ""));
        harness.version_stdout = Ok("opencode 1.14.20\n");
        harness.inventory = Err("opencode models failed");
        let snapshot = harness.check().await;
        assert_eq!(snapshot["status"], "error");
        assert_eq!(snapshot["installed"], true);
        assert_eq!(snapshot["version"], "1.14.19");
        assert_eq!(snapshot["installedVersion"], "1.14.20");
        assert_eq!(snapshot["models"], json!([]));
        assert_eq!(
            snapshot["message"],
            "Failed to load OpenCode provider inventory: opencode models failed"
        );
    }

    const REJECTED: &str =
        "OpenCode server rejected authentication. Check the server URL and password.";

    // status.test.ts:1112
    #[tokio::test]
    async fn keeps_explicit_authentication_rejection_actionable() {
        for detail in [
            "401 Unauthorized",
            "403 Forbidden",
            "status=401 body={}",
            "status=403 body={}",
            "HTTP 401",
            "HTTP/1.1 403",
            "Response status code: 401",
            "Response status code: 403",
            "Request failed with status code 401",
            "Request failed with status code 403",
        ] {
            let mut harness = harness(settings("http://127.0.0.1:9999", ""));
            harness.connection_error = Some(detail.to_owned());
            let snapshot = harness.check().await;
            assert_eq!(snapshot["status"], "error", "{detail}");
            assert_eq!(snapshot["auth"]["status"], "unauthenticated", "{detail}");
            assert_eq!(snapshot["message"], REJECTED, "{detail}");
        }
    }

    // status.test.ts:1139
    #[tokio::test]
    async fn keeps_connection_failures_on_auth_code_ports_retryable() {
        for port in [401, 403, 4010, 4030] {
            let server_url = format!("http://127.0.0.1:{port}");
            let mut harness = harness(settings(&server_url, ""));
            harness.connection_error = Some(format!("connect ECONNREFUSED 127.0.0.1:{port}"));
            let snapshot = harness.check().await;
            assert_eq!(snapshot["status"], "error");
            assert_eq!(snapshot["auth"]["status"], "unknown");
            assert_eq!(
                snapshot["message"],
                json!(format!(
                    "Couldn't reach the configured OpenCode server at {server_url}. Check that the server is running and the URL is correct."
                ))
            );
        }
    }

    // status.test.ts:1154
    #[tokio::test]
    async fn routes_a_configured_open_code_2_server_to_the_2x_check_never_via_1x() {
        let mut harness = harness(settings("http://127.0.0.1:9999", "secret-password"));
        harness.server = replay(OPENCODE_2_RESPONSES, "secret-password");
        let snapshot = harness.check().await;
        assert_eq!(snapshot["status"], "warning");
        assert_eq!(snapshot["version"], "2.0.18");
        assert!(!snapshot.contains_key("installedVersion"));
        assert_eq!(
            snapshot["supportedRuntimeModes"],
            json!([
                "approval-required",
                "auto-accept-edits",
                "auto",
                "full-access"
            ])
        );
        assert_eq!(harness.clients(), 0);
    }

    // status.test.ts:1180
    #[tokio::test]
    async fn reports_a_rejected_open_code_2_password_as_an_auth_error_not_a_version() {
        let mut harness = harness(settings("http://127.0.0.1:9999", "wrong"));
        harness.server = replay(OPENCODE_2_RESPONSES, "secret-password");
        let snapshot = harness.check().await;
        assert_eq!(snapshot["status"], "error");
        assert_eq!(snapshot["message"], REJECTED);
    }

    // status.test.ts:1197
    #[tokio::test]
    async fn reports_a_version_the_policy_rates_broken_before_loading_inventory() {
        let mut harness = harness(settings("", ""));
        harness.broken = true;
        let snapshot = harness.check().await;
        assert_eq!(snapshot["status"], "error");
        let message = snapshot["message"].as_str().unwrap();
        assert!(
            message.contains("OpenCode 1.14.19 does not work"),
            "{message}"
        );
        assert_eq!(harness.clients(), 0);
    }

    // status.test.ts:1220
    #[tokio::test]
    async fn reports_a_failed_server_connection_before_loading_inventory() {
        let mut harness = harness(settings("http://127.0.0.1:9999", ""));
        harness.connection_error = Some("OpenCode server refused the connection.".to_owned());
        let snapshot = harness.check().await;
        assert_eq!(snapshot["status"], "error");
        assert_eq!(snapshot["models"], json!([]));
        let message = snapshot["message"].as_str().unwrap();
        assert!(message.contains("refused the connection"), "{message}");
        assert_eq!(harness.clients(), 0);
    }

    #[tokio::test]
    async fn a_disabled_provider_is_not_probed() {
        let mut harness = harness(settings("http://127.0.0.1:9999", ""));
        harness.settings.enabled = false;
        let snapshot = harness.check().await;
        assert_eq!(snapshot["status"], "disabled");
        assert_eq!(
            snapshot["message"],
            "OpenCode is disabled in Ortres settings. A server URL is configured."
        );
        assert_eq!(harness.clients(), 0);
    }
}
