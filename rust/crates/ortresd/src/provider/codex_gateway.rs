#![allow(dead_code)]
//! Port of `apps/server/src/provider/codexGateway.ts`.

use std::any::Any;
use std::cmp::Ordering;
use std::path::PathBuf;
use std::sync::Arc;

use futures::future::BoxFuture;
use ortres_provider::provider_core::server_inference_gateway::{
    InferenceApiProtocol, ManagedInferenceModel, ManagedInferenceServer, ManagedServerCredential,
    ManagedServerResolution,
};
use ortres_provider::server_mcp_session::InferenceGatewayCredential;
use ortres_shared::semver::compare_semver_versions;
use serde_json::{Map, Value, json};

use super::codex_fallback_instructions::CODEX_FALLBACK_BASE_INSTRUCTIONS;

/// Codex reads the bearer from the variable `env_key` names, so it never reaches argv.
pub const CODEX_GATEWAY_TOKEN_ENV: &str = "T3_INFERENCE_TOKEN";

/// The `InferenceApiProtocol` Codex speaks.
const RESPONSES_PROTOCOL: InferenceApiProtocol = InferenceApiProtocol::Responses;

/// Stands in for the `Scope` a background credential lives in: dropping it revokes the credential.
pub type CredentialLease = Box<dyn Any + Send>;

/// The methods of `InferenceGatewayAccess` that Codex calls. The struct `ortres-provider` declares
/// holds plain function pointers, which cannot reach a running gateway.
pub trait InferenceGatewayAccess: Send + Sync {
    fn resolve<'a>(
        &'a self,
        instance_id: &'a str,
        protocol: InferenceApiProtocol,
    ) -> BoxFuture<'a, Option<ManagedServerResolution>>;

    fn managed_server<'a>(
        &'a self,
        instance_id: &'a str,
        protocol: InferenceApiProtocol,
    ) -> BoxFuture<'a, Option<ManagedInferenceServer>>;

    fn background_credential<'a>(
        &'a self,
        instance_id: &'a str,
        protocol: InferenceApiProtocol,
    ) -> BoxFuture<'a, Option<(ManagedServerCredential, CredentialLease)>>;
}

/// `CodexGatewayLaunch`. The environment holds the token, so this has no `Debug` either.
#[derive(Clone, PartialEq, Eq)]
pub struct CodexGatewayLaunch {
    pub args: Vec<String>,
    pub environment: Vec<(String, String)>,
}

fn toml_string(value: &str) -> String {
    Value::from(value).to_string()
}

/// The oldest Codex verified to read `model_catalog_json`; older ones get only a context window.
const CODEX_MODEL_CATALOG_MIN_VERSION: &str = "0.166.0";

const CODEX_REASONING_EFFORTS: [&str; 8] = [
    "none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra",
];

/// Codex's model metadata for each served model. Beyond the served window and the efforts the
/// server reports, entries match what Codex assumes for an unknown model, minus image input.
pub fn codex_model_catalog(server: &ManagedInferenceServer) -> Value {
    let model_entry = |model: &ManagedInferenceModel| {
        let mut entry = Map::new();
        entry.insert("slug".to_owned(), json!(model.id));
        entry.insert("display_name".to_owned(), json!(model.id));
        if let Some(context_window) = model.context_window {
            entry.insert("context_window".to_owned(), json!(context_window));
        }
        let efforts: Vec<Value> = model
            .reasoning_efforts
            .iter()
            .flatten()
            .filter(|effort| CODEX_REASONING_EFFORTS.contains(&effort.as_str()))
            .map(|effort| json!({ "effort": effort, "description": effort }))
            .collect();
        entry.insert("supported_reasoning_levels".to_owned(), json!(efforts));
        entry.insert("shell_type".to_owned(), json!("unified_exec"));
        entry.insert("visibility".to_owned(), json!("list"));
        entry.insert("supported_in_api".to_owned(), json!(true));
        entry.insert("priority".to_owned(), json!(0));
        entry.insert(
            "base_instructions".to_owned(),
            json!(CODEX_FALLBACK_BASE_INSTRUCTIONS),
        );
        entry.insert("support_verbosity".to_owned(), json!(false));
        entry.insert(
            "truncation_policy".to_owned(),
            json!({ "mode": "bytes", "limit": 10_000 }),
        );
        entry.insert("supports_parallel_tool_calls".to_owned(), json!(true));
        entry.insert("experimental_supported_tools".to_owned(), json!([]));
        entry.insert("input_modalities".to_owned(), json!(["text"]));
        Value::Object(entry)
    };
    json!({ "models": server.models.iter().map(model_entry).collect::<Vec<_>>() })
}

fn codex_model_catalog_json(server: &ManagedInferenceServer) -> String {
    codex_model_catalog(server).to_string()
}

/// App-server takes only `-c` overrides. Web search is a hosted tool and multi-agent spawns agents
/// T3 does not route; servers that run function tools only reject the first.
/// Without a model catalog Codex has no metadata for local models, so it is told the smallest
/// window the server serves.
pub fn codex_gateway_launch(
    held: &ManagedServerCredential,
    model_catalog_path: Option<&str>,
) -> CodexGatewayLaunch {
    let ManagedServerCredential { server, credential } = held;
    let provider = format!("t3-{}", server.server_id);
    let mut overrides = vec![
        format!(
            "model_providers.{provider}={{name={},base_url={},wire_api=\"responses\",env_key={}}}",
            toml_string(&format!("{} (T3)", server.display_name)),
            toml_string(&credential.base_url),
            toml_string(CODEX_GATEWAY_TOKEN_ENV),
        ),
        format!("model_provider={}", toml_string(&provider)),
        "features.multi_agent=false".to_owned(),
        "web_search=\"disabled\"".to_owned(),
    ];
    let smallest_window = server
        .models
        .iter()
        .filter_map(|model| model.context_window)
        .min();
    if let Some(path) = model_catalog_path {
        overrides.push(format!("model_catalog_json={}", toml_string(path)));
    } else if let Some(window) = smallest_window {
        overrides.push(format!("model_context_window={window}"));
    }
    CodexGatewayLaunch {
        args: overrides
            .into_iter()
            .flat_map(|value| ["-c".to_owned(), value])
            .collect(),
        environment: vec![(CODEX_GATEWAY_TOKEN_ENV.to_owned(), credential.token.clone())],
    }
}

/// A linked instance may fall back to its own login only once the user disabled its server.
pub fn codex_without_gateway_refusal(
    resolution: Option<&ManagedServerResolution>,
) -> Option<String> {
    match resolution? {
        ManagedServerResolution::Managed { .. } => Some(
            "Ortres could not route this request through its gateway, and this Codex instance runs local models, so it does not use the cloud instead."
                .to_owned(),
        ),
        ManagedServerResolution::Unmanaged {
            reason,
            local: Some(true),
        } => Some(format!(
            "{reason} This Codex instance runs local models, so it waits instead of using the cloud."
        )),
        ManagedServerResolution::Unmanaged { .. } => None,
    }
}

/// `CodexModelCatalogTarget`.
#[derive(Clone)]
pub struct CodexModelCatalogTarget {
    pub directory: PathBuf,
    /// The installed Codex version, when known; the catalog needs a version that reads it.
    pub codex_version: Arc<dyn Fn() -> BoxFuture<'static, Option<String>> + Send + Sync>,
}

/// JavaScript `encodeURIComponent`.
fn encode_uri_component(value: &str) -> String {
    let mut encoded = String::new();
    for &byte in value.as_bytes() {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            encoded.push(char::from(byte));
        } else {
            encoded.push_str(&format!("%{byte:02X}"));
        }
    }
    encoded
}

/// `Hash.string(content) >>> 0` of the `effect` package.
fn effect_string_hash(content: &str) -> u32 {
    let units: Vec<u16> = content.encode_utf16().collect();
    let hash = units.iter().rev().fold(5381_u32, |hash, unit| {
        hash.wrapping_mul(33) ^ u32::from(*unit)
    });
    (hash & 0xbfff_ffff) | ((hash >> 1) & 0x4000_0000)
}

/// Named by content and staged under a temporary name, so a running app-server's catalog never
/// changes and concurrent sessions never see a partial file.
async fn write_codex_model_catalog(
    target: &CodexModelCatalogTarget,
    server: &ManagedInferenceServer,
) -> std::io::Result<Option<String>> {
    let supported = (target.codex_version)().await.is_some_and(|version| {
        compare_semver_versions(&version, CODEX_MODEL_CATALOG_MIN_VERSION) != Ordering::Less
    });
    if !supported {
        return Ok(None);
    }
    let content = codex_model_catalog_json(server);
    let catalog_path = target.directory.join(format!(
        "{}-{:x}.json",
        encode_uri_component(&server.server_id),
        effect_string_hash(&content)
    ));
    let directory = target.directory.clone();
    let written = tokio::task::spawn_blocking(move || {
        if !catalog_path.try_exists()? {
            std::fs::create_dir_all(&directory)?;
            let staging = tempfile::Builder::new()
                .prefix(".catalog-")
                .tempdir_in(&directory)?;
            let staged = staging.path().join("catalog.json");
            std::fs::write(&staged, content)?;
            std::fs::rename(&staged, &catalog_path)?;
        }
        Ok::<_, std::io::Error>(catalog_path)
    })
    .await
    .map_err(std::io::Error::other)??;
    Ok(Some(written.to_string_lossy().into_owned()))
}

struct ManagedSource {
    gateway: Arc<dyn InferenceGatewayAccess>,
    instance_id: String,
    catalog: Option<CodexModelCatalogTarget>,
}

/// `CodexGatewaySource`.
pub struct CodexGatewaySource {
    managed: Option<ManagedSource>,
}

/// `unmanaged`.
const UNMANAGED: CodexGatewaySource = CodexGatewaySource { managed: None };

/// Without T3's gateway service (tests, other hosts) Codex runs unmanaged. Sessions get a model
/// catalog when given a target; otherwise, or if it cannot be written, they run as before.
pub fn make_codex_gateway_source(
    access: Option<Arc<dyn InferenceGatewayAccess>>,
    instance_id: &str,
    catalog: Option<CodexModelCatalogTarget>,
) -> CodexGatewaySource {
    let Some(gateway) = access else {
        return UNMANAGED;
    };
    CodexGatewaySource {
        managed: Some(ManagedSource {
            gateway,
            instance_id: instance_id.to_owned(),
            catalog,
        }),
    }
}

impl CodexGatewaySource {
    /// `None` when the instance is not linked to an inference server.
    pub async fn resolution(&self) -> Option<ManagedServerResolution> {
        let source = self.managed.as_ref()?;
        source
            .gateway
            .resolve(&source.instance_id, RESPONSES_PROTOCOL)
            .await
    }

    /// An app-server is opened per thread session, so it uses that session's credential:
    /// `mcpSession.inferenceGateway`.
    pub async fn for_session(
        &self,
        session_credential: Option<&InferenceGatewayCredential>,
    ) -> Option<CodexGatewayLaunch> {
        let source = self.managed.as_ref()?;
        let credential = session_credential?;
        let server = source
            .gateway
            .managed_server(&source.instance_id, RESPONSES_PROTOCOL)
            .await?;
        if server.server_id != credential.server_id {
            return None;
        }
        let catalog_path = source.catalog_path_for(&server).await;
        let held = ManagedServerCredential {
            server,
            credential: credential.clone(),
        };
        Some(codex_gateway_launch(&held, catalog_path.as_deref()))
    }

    /// Text generation borrows a background credential for as long as it keeps the lease.
    pub async fn for_background(&self) -> Option<(CodexGatewayLaunch, CredentialLease)> {
        let source = self.managed.as_ref()?;
        let (held, lease) = source
            .gateway
            .background_credential(&source.instance_id, RESPONSES_PROTOCOL)
            .await?;
        Some((codex_gateway_launch(&held, None), lease))
    }

    /// Why Codex must not run without the gateway right now, or `None` when its own login may run
    /// it. Without the gateway Codex uses that login, which is the cloud, so a local link refuses.
    pub async fn without_gateway(&self) -> Option<String> {
        codex_without_gateway_refusal(self.resolution().await.as_ref())
    }
}

impl ManagedSource {
    async fn catalog_path_for(&self, server: &ManagedInferenceServer) -> Option<String> {
        match write_codex_model_catalog(self.catalog.as_ref()?, server).await {
            Ok(path) => path,
            Err(error) => {
                tracing::warn!(%error, "Codex runs without a model catalog");
                None
            }
        }
    }
}

/// A managed instance offers only its server's models, since every thread it opens talks to that
/// server; otherwise the status says why the link is not used. `draft` is a server provider draft
/// as JSON.
pub fn with_codex_gateway_status(
    mut draft: Map<String, Value>,
    resolution: Option<&ManagedServerResolution>,
) -> Map<String, Value> {
    let Some(resolution) = resolution else {
        return draft;
    };
    if draft.get("enabled") != Some(&Value::Bool(true)) {
        return draft;
    }
    match resolution {
        ManagedServerResolution::Unmanaged { reason, local } => {
            // Unmanaged Codex uses its own login, which is the cloud; a local instance waits instead.
            let local = *local == Some(true);
            let note = if local {
                format!("{reason} Codex waits for it instead of running in the cloud.")
            } else {
                format!("{reason} Codex runs unmanaged.")
            };
            let message = match draft.get("message").and_then(Value::as_str) {
                Some(message) if !message.is_empty() => format!("{message} {note}"),
                _ => note,
            };
            draft.insert("message".to_owned(), Value::String(message));
            if local {
                draft.insert("models".to_owned(), json!([]));
            }
        }
        ManagedServerResolution::Managed { server } => {
            draft.insert(
                "message".to_owned(),
                Value::String(format!(
                    "Experimental: Ortres runs Codex on {} as t3-{}.",
                    server.display_name, server.server_id
                )),
            );
            let model_entry = |(index, model): (usize, &ManagedInferenceModel)| {
                let mut entry = Map::new();
                entry.insert("slug".to_owned(), json!(model.id));
                entry.insert("name".to_owned(), json!(model.id));
                entry.insert("subProvider".to_owned(), json!(server.display_name));
                entry.insert("isCustom".to_owned(), json!(false));
                if index == 0 {
                    entry.insert("isDefault".to_owned(), json!(true));
                }
                entry.insert(
                    "capabilities".to_owned(),
                    json!({ "optionDescriptors": [] }),
                );
                Value::Object(entry)
            };
            draft.insert(
                "models".to_owned(),
                server.models.iter().enumerate().map(model_entry).collect(),
            );
        }
    }
    draft
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
mod tests {
    use std::path::Path;
    use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

    use pretty_assertions::assert_eq;

    use super::*;

    fn server() -> ManagedInferenceServer {
        ManagedInferenceServer {
            server_id: "rtx".to_owned(),
            display_name: "rtx".to_owned(),
            models: vec![
                ManagedInferenceModel {
                    id: "GLM-5.3-Flash".to_owned(),
                    context_window: Some(813_056),
                    max_output_tokens: Some(131_072),
                    reasoning_efforts: Some(
                        ["max", "high", "turbo", "low"].map(str::to_owned).to_vec(),
                    ),
                    images: None,
                },
                ManagedInferenceModel {
                    id: "tiny".to_owned(),
                    context_window: Some(32_768),
                    max_output_tokens: None,
                    reasoning_efforts: None,
                    images: None,
                },
            ],
        }
    }

    fn credential() -> InferenceGatewayCredential {
        InferenceGatewayCredential {
            server_id: "rtx".to_owned(),
            base_url: "http://t3/inference/rtx/v1".to_owned(),
            token: "secret".to_owned(),
        }
    }

    fn held() -> ManagedServerCredential {
        ManagedServerCredential {
            server: server(),
            credential: credential(),
        }
    }

    fn unmanaged(reason: &str, local: Option<bool>) -> ManagedServerResolution {
        ManagedServerResolution::Unmanaged {
            reason: reason.to_owned(),
            local,
        }
    }

    struct Access {
        resolution: ManagedServerResolution,
        lease_dropped: Arc<AtomicBool>,
    }

    struct Lease(Arc<AtomicBool>);

    impl Drop for Lease {
        fn drop(&mut self) {
            self.0.store(true, AtomicOrdering::SeqCst);
        }
    }

    impl Access {
        fn source(
            resolution: ManagedServerResolution,
            catalog: Option<CodexModelCatalogTarget>,
        ) -> CodexGatewaySource {
            let access = Access {
                resolution,
                lease_dropped: Arc::default(),
            };
            make_codex_gateway_source(Some(Arc::new(access)), "codex_local", catalog)
        }

        fn server_for(&self, protocol: InferenceApiProtocol) -> Option<ManagedInferenceServer> {
            match &self.resolution {
                ManagedServerResolution::Managed { server }
                    if protocol == InferenceApiProtocol::Responses =>
                {
                    Some(server.clone())
                }
                _ => None,
            }
        }
    }

    impl InferenceGatewayAccess for Access {
        fn resolve<'a>(
            &'a self,
            _: &'a str,
            _: InferenceApiProtocol,
        ) -> BoxFuture<'a, Option<ManagedServerResolution>> {
            Box::pin(async { Some(self.resolution.clone()) })
        }

        fn managed_server<'a>(
            &'a self,
            _: &'a str,
            protocol: InferenceApiProtocol,
        ) -> BoxFuture<'a, Option<ManagedInferenceServer>> {
            Box::pin(async move { self.server_for(protocol) })
        }

        fn background_credential<'a>(
            &'a self,
            _: &'a str,
            protocol: InferenceApiProtocol,
        ) -> BoxFuture<'a, Option<(ManagedServerCredential, CredentialLease)>> {
            Box::pin(async move {
                let held = ManagedServerCredential {
                    server: self.server_for(protocol)?,
                    credential: credential(),
                };
                let lease: CredentialLease = Box::new(Lease(self.lease_dropped.clone()));
                Some((held, lease))
            })
        }
    }

    fn has_context_window(launch: &CodexGatewayLaunch) -> bool {
        launch
            .args
            .iter()
            .any(|arg| arg.starts_with("model_context_window"))
    }

    #[test]
    fn points_app_server_at_the_gateways_responses_route_with_the_token_only_in_env() {
        let launch = codex_gateway_launch(&held(), None);
        assert_eq!(
            launch.args,
            [
                "-c",
                r#"model_providers.t3-rtx={name="rtx (T3)",base_url="http://t3/inference/rtx/v1",wire_api="responses",env_key="T3_INFERENCE_TOKEN"}"#,
                "-c",
                r#"model_provider="t3-rtx""#,
                "-c",
                "features.multi_agent=false",
                "-c",
                r#"web_search="disabled""#,
                "-c",
                "model_context_window=32768",
            ]
        );
        assert_eq!(
            launch.environment,
            [("T3_INFERENCE_TOKEN".to_owned(), "secret".to_owned())]
        );
        assert!(!launch.args.join(" ").contains("secret"));

        let mut unsized_server = held();
        unsized_server.server.models = vec![ManagedInferenceModel {
            id: "tiny".to_owned(),
            context_window: None,
            max_output_tokens: None,
            reasoning_efforts: None,
            images: None,
        }];
        assert!(!has_context_window(&codex_gateway_launch(
            &unsized_server,
            None
        )));

        let catalogued = codex_gateway_launch(&held(), Some("/cache/rtx.json"));
        assert_eq!(
            catalogued.args[catalogued.args.len() - 2..],
            ["-c", r#"model_catalog_json="/cache/rtx.json""#]
        );
        assert!(!has_context_window(&catalogued));
    }

    #[test]
    fn a_catalog_gives_each_served_model_its_own_window_and_only_the_efforts_codex_knows() {
        let catalog = codex_model_catalog(&server());
        let glm = &catalog["models"][0];
        assert_eq!(glm["slug"], "GLM-5.3-Flash");
        assert_eq!(glm["context_window"], 813_056);
        assert_eq!(
            glm["supported_reasoning_levels"],
            json!([
                { "effort": "max", "description": "max" },
                { "effort": "high", "description": "high" },
                { "effort": "low", "description": "low" },
            ])
        );
        assert_eq!(glm["input_modalities"], json!(["text"]));
        assert_eq!(glm["experimental_supported_tools"], json!([]));
        assert!(!glm["base_instructions"].as_str().unwrap().is_empty());
        assert!(glm.get("web_search_tool_type").is_none());
        let tiny = &catalog["models"][1];
        assert_eq!(tiny["context_window"], 32_768);
        assert_eq!(tiny["supported_reasoning_levels"], json!([]));
    }

    async fn last_arg(version: Option<&str>, directory: &Path) -> String {
        let version = version.map(str::to_owned);
        let target = CodexModelCatalogTarget {
            directory: directory.to_owned(),
            codex_version: Arc::new(move || {
                let version = version.clone();
                Box::pin(async move { version })
            }),
        };
        let managed = ManagedServerResolution::Managed { server: server() };
        let launch = Access::source(managed, Some(target))
            .for_session(Some(&credential()))
            .await
            .unwrap();
        launch.args.last().unwrap().clone()
    }

    #[tokio::test]
    async fn a_session_gets_the_catalog_only_from_a_codex_that_reads_it_and_never_fails_on_it() {
        let temp = tempfile::tempdir().unwrap();
        let directory = temp.path();

        let catalog_arg = last_arg(Some("0.167.0"), directory).await;
        let catalog_path: String =
            serde_json::from_str(catalog_arg.strip_prefix("model_catalog_json=").unwrap()).unwrap();
        let catalog_path = Path::new(&catalog_path);
        assert_eq!(catalog_path.parent(), Some(directory));
        let written: Value =
            serde_json::from_str(&std::fs::read_to_string(catalog_path).unwrap()).unwrap();
        assert_eq!(written, codex_model_catalog(&server()));
        assert_eq!(last_arg(Some("0.167.0"), directory).await, catalog_arg);
        let names: Vec<_> = std::fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(names, [catalog_path]);

        let window = "model_context_window=32768";
        assert_eq!(last_arg(Some("0.165.2"), directory).await, window);
        assert_eq!(last_arg(None, directory).await, window);
        assert_eq!(last_arg(Some("0.167.0"), catalog_path).await, window);
    }

    #[tokio::test]
    async fn a_session_launches_managed_only_with_its_own_credential_for_a_responses_server() {
        let managed = Access::source(ManagedServerResolution::Managed { server: server() }, None);
        let launch = managed.for_session(Some(&credential())).await.unwrap();
        assert_eq!(
            launch.environment,
            [("T3_INFERENCE_TOKEN".to_owned(), "secret".to_owned())]
        );
        assert!(managed.for_session(None).await.is_none());
        let other = InferenceGatewayCredential {
            server_id: "spark1".to_owned(),
            ..credential()
        };
        assert!(managed.for_session(Some(&other)).await.is_none());

        let no_responses = Access::source(unmanaged("No Responses API.", None), None);
        assert!(
            no_responses
                .for_session(Some(&credential()))
                .await
                .is_none()
        );
    }

    fn draft() -> Map<String, Value> {
        let draft = json!({ "enabled": true, "message": "Signed in.", "models": [] });
        draft.as_object().unwrap().clone()
    }

    #[test]
    fn a_managed_status_offers_the_servers_models_and_an_unmanaged_one_says_why() {
        let resolution = ManagedServerResolution::Managed { server: server() };
        let managed = with_codex_gateway_status(draft(), Some(&resolution));
        assert_eq!(
            managed["message"],
            "Experimental: Ortres runs Codex on rtx as t3-rtx."
        );
        assert_eq!(
            managed["models"],
            json!([
                {
                    "slug": "GLM-5.3-Flash",
                    "name": "GLM-5.3-Flash",
                    "subProvider": "rtx",
                    "isCustom": false,
                    "isDefault": true,
                    "capabilities": { "optionDescriptors": [] },
                },
                {
                    "slug": "tiny",
                    "name": "tiny",
                    "subProvider": "rtx",
                    "isCustom": false,
                    "capabilities": { "optionDescriptors": [] },
                },
            ])
        );
        let status =
            with_codex_gateway_status(draft(), Some(&unmanaged("No Responses API.", None)));
        assert_eq!(
            status["message"],
            "Signed in. No Responses API. Codex runs unmanaged."
        );

        let mut cloud_models = draft();
        cloud_models.insert("models".to_owned(), managed["models"].clone());
        let waiting = with_codex_gateway_status(
            cloud_models,
            Some(&unmanaged("Inference server rtx is not ready.", Some(true))),
        );
        assert_eq!(
            waiting["message"],
            "Signed in. Inference server rtx is not ready. Codex waits for it instead of running in the cloud."
        );
        assert_eq!(waiting["models"], json!([]));
        assert_eq!(with_codex_gateway_status(draft(), None), draft());
    }

    #[test]
    fn lets_codex_use_its_own_login_without_the_gateway_only_once_the_server_is_disabled() {
        assert_eq!(codex_without_gateway_refusal(None), None);
        let disabled = unmanaged("Inference server rtx is disabled.", None);
        assert_eq!(codex_without_gateway_refusal(Some(&disabled)), None);
        let waiting = codex_without_gateway_refusal(Some(&unmanaged("Not ready.", Some(true))));
        assert!(
            waiting
                .unwrap()
                .contains("waits instead of using the cloud")
        );
        // Managed but without a launch: a missing credential must not fall back to the cloud either.
        let managed = ManagedServerResolution::Managed { server: server() };
        let refusal = codex_without_gateway_refusal(Some(&managed));
        assert!(refusal.unwrap().contains("does not use the cloud"));
    }

    #[tokio::test]
    async fn a_background_launch_holds_its_credential_until_the_lease_is_dropped() {
        let lease_dropped = Arc::new(AtomicBool::new(false));
        let access = Access {
            resolution: ManagedServerResolution::Managed { server: server() },
            lease_dropped: lease_dropped.clone(),
        };
        let source = make_codex_gateway_source(Some(Arc::new(access)), "codex_local", None);
        let (launch, lease) = source.for_background().await.unwrap();
        assert!(launch == codex_gateway_launch(&held(), None));
        assert!(!lease_dropped.load(AtomicOrdering::SeqCst));
        drop(lease);
        assert!(lease_dropped.load(AtomicOrdering::SeqCst));
    }

    #[tokio::test]
    async fn codex_runs_unmanaged_without_a_gateway_service() {
        let source = make_codex_gateway_source(None, "codex_local", None);
        assert_eq!(source.resolution().await, None);
        assert!(source.for_session(Some(&credential())).await.is_none());
        assert!(source.for_background().await.is_none());
        assert_eq!(source.without_gateway().await, None);
    }

    /// `h = (h * 33) ^ unit` from the last UTF-16 unit, then `optimize`.
    #[test]
    fn hashes_strings_as_effect_does() {
        assert_eq!(effect_string_hash(""), 5381);
        assert_eq!(effect_string_hash("a"), (5381 * 33) ^ 97);
        assert_eq!(effect_string_hash("ab"), (((5381 * 33) ^ 98) * 33) ^ 97);
    }
}
