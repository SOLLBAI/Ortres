#![allow(dead_code)]
#![allow(clippy::result_large_err, clippy::type_complexity)]

//! Port of `apps/server/src/provider/Drivers/CodexManagedProvider.ts`: the Codex instance whose
//! install and ChatGPT login Ortres manages.

use std::collections::HashMap;
use std::sync::Arc;

use futures::future::BoxFuture;
use futures::{FutureExt as _, StreamExt as _};
use ortres_provider::provider_core::server_driver::{ProviderDriverCreateInput, ProviderInstance};
use ortres_provider::provider_core::server_driver_snapshot::{
    DriverIdentity, DriverSnapshot, DriverSnapshotHooks, DriverSnapshotInput,
    make_driver_snapshot_with, manual_only_maintenance, snapshot_json,
};
use ortres_provider::provider_core::server_errors::ProviderDriverError;
use ortres_provider::provider_core::server_provider_auth_flow::{
    Controller, ProviderAuthScope, ProviderSetupError,
};
use ortres_provider::provider_core::server_snapshot::ManagedServerProvider as _;
use ortres_provider::provider_core::server_text_generation_operations::{
    ProviderTextGeneration, Request, Runner,
};
use ortres_provider::provider_core::server_text_generation_utils::TextGenerationError;
use ortres_shared::js_text::js_trim;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::codex_driver::{
    AbortOnDrop, CodexAdapterV2Options, CodexDriverEnv, DRIVER_KIND, apply_usage_limits,
    snapshot_models, text_generation_settings,
};
use super::codex_home_layout::ensure_shadow_auth_is_private::codex_continuation_identity;
use super::codex_home_layout::{CodexHomeLayout, CodexHomeMode};
use crate::provider::codex_gateway::{
    CodexGatewaySource, make_codex_gateway_source, with_codex_gateway_status,
};
use crate::provider::codex_installation::{CodexExecutable, CodexInstallationError};
use crate::provider::codex_provider::{
    CodexAppServerLaunch, CodexSettings, check_codex_provider_status, make_pending_codex_provider,
    probe_codex_skills_for_cwd,
};
use crate::text_generation::codex_text_generation::{
    CodexEffectiveRuntime as TextGenerationRuntime, make_codex_text_generation,
};

const REQUIRED_SCOPE: &str = "chatgpt.tokens.use.direct";

/// `CodexChatGptCredentials`. It holds tokens, so it has no `Debug`.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexChatGptCredentials {
    pub client_id: String,
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at: f64,
    pub earliest_refresh_at: Option<f64>,
    pub scopes: Vec<String>,
    pub subject: String,
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issuer: Option<String>,
}

impl CodexChatGptCredentials {
    fn shares_tokens(&self) -> bool {
        self.scopes.iter().any(|scope| scope == REQUIRED_SCOPE)
    }

    fn trimmed_email(&self) -> Option<&str> {
        self.email
            .as_deref()
            .map(js_trim)
            .filter(|email| !email.is_empty())
    }
}

type SetupFuture<T> = BoxFuture<'static, Result<T, ProviderSetupError>>;

/// What `makeCodexChatGptAuth` returns, as far as the managed provider reads it.
#[derive(Clone)]
pub struct CodexChatGptAuth {
    pub controller: Controller,
    pub read: Arc<dyn Fn() -> SetupFuture<Option<CodexChatGptCredentials>> + Send + Sync>,
    pub access: Arc<dyn Fn() -> SetupFuture<CodexChatGptCredentials> + Send + Sync>,
    pub profile_key: Arc<dyn Fn(&CodexChatGptCredentials) -> String + Send + Sync>,
}

/// `CodexEffectiveRuntime`.
#[derive(Debug, Clone, PartialEq)]
pub struct CodexEffectiveRuntime {
    pub config: CodexSettings,
    pub environment: HashMap<String, String>,
    pub revision: String,
}

/// `runtime.resolve`: what it acquires is released when the scope closes.
pub type ResolveManagedRuntime =
    Arc<dyn Fn(ProviderAuthScope) -> SetupFuture<CodexEffectiveRuntime> + Send + Sync>;

/// What `makeCodexManagedRuntime` returns.
#[derive(Clone)]
pub struct CodexManagedRuntime {
    pub auth: CodexChatGptAuth,
    pub resolve: ResolveManagedRuntime,
    /// `installation.resolve()`.
    pub resolve_installation: Arc<
        dyn Fn() -> BoxFuture<'static, Result<CodexExecutable, CodexInstallationError>>
            + Send
            + Sync,
    >,
    pub home_path: String,
    pub home_layout: CodexHomeLayout,
}

/// The options of `makeCodexManagedRuntime`.
#[derive(Debug, Clone, PartialEq)]
pub struct CodexManagedRuntimeOptions {
    pub instance_id: String,
    pub enabled: bool,
    pub environment: HashMap<String, String>,
    pub config: CodexSettings,
}

/// `makeCodexManagedRuntime`.
pub type MakeCodexManagedRuntime = Arc<
    dyn Fn(
            CodexManagedRuntimeOptions,
        ) -> BoxFuture<'static, Result<CodexManagedRuntime, ProviderDriverError>>
        + Send
        + Sync,
>;

/// `Effect.scoped`: closes the scope however its user ends.
pub(crate) struct Scoped(pub(crate) ProviderAuthScope);

impl Scoped {
    pub(crate) fn make() -> Self {
        Self(ProviderAuthScope::make())
    }
}

impl Drop for Scoped {
    fn drop(&mut self) {
        if let Ok(tasks) = tokio::runtime::Handle::try_current() {
            let scope = self.0.clone();
            tasks.spawn(async move { scope.close().await });
        }
    }
}

/// `resolveRuntime`: `withAccess(runtime.resolve)`.
async fn resolve_runtime(
    runtime: &CodexManagedRuntime,
    scope: &Scoped,
) -> Result<CodexEffectiveRuntime, ProviderSetupError> {
    let resolve = Arc::clone(&runtime.resolve);
    let controller = &runtime.auth.controller;
    controller
        .with_access(&scope.0, move |session| resolve(session))
        .await
}

fn into_map(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

fn patched(mut base: Map<String, Value>, patch: Value) -> Map<String, Value> {
    base.extend(into_map(patch));
    base
}

fn usage_limits(checked_at: &Value) -> Value {
    json!({
        "checkedAt": checked_at,
        "windows": [],
        "unavailable": {
            "reason": "unsupported",
            "message": "ChatGPT tracks subscription usage across connected apps. Open Usage settings with the account you connected to Codex.",
        },
        "externalUsage": {
            "label": "ChatGPT usage",
            "url": "https://chatgpt.com/#settings/Usage",
        },
    })
}

fn with_email(mut auth: Value, credentials: Option<&CodexChatGptCredentials>) -> Value {
    if let Some(email) = credentials.and_then(CodexChatGptCredentials::trimmed_email) {
        auth["email"] = json!(email);
    }
    auth
}

struct ManagedCheck {
    env: CodexDriverEnv,
    instance_id: String,
    enabled: bool,
    config: CodexSettings,
    runtime: CodexManagedRuntime,
    gateway: CodexGatewaySource,
}

impl ManagedCheck {
    /// The fields that every snapshot of a managed instance has.
    fn common(&self) -> Value {
        let layout = &self.runtime.home_layout;
        let shadow_home_path =
            (layout.mode == CodexHomeMode::AuthOverlay).then_some(self.runtime.home_path.as_str());
        json!({
            "setup": { "canAuthenticate": true, "canInstall": true },
            "runtimePaths": {
                "homePath": layout.shared_home_path,
                "shadowHomePath": shadow_home_path,
            },
        })
    }

    /// `pending`.
    fn pending(&self) -> Map<String, Value> {
        let settings = CodexSettings {
            enabled: self.enabled,
            custom_models: Vec::new(),
            ..self.config.clone()
        };
        let draft = make_pending_codex_provider(&settings, &(self.env.codex.now_iso)());
        patched(patched(draft, json!({ "models": [] })), self.common())
    }

    async fn read_saved(&self) -> Option<CodexChatGptCredentials> {
        (self.runtime.auth.read)().await.unwrap_or(None)
    }

    /// `check`.
    async fn check(&self) -> Map<String, Value> {
        let base = self.pending();
        if !self.enabled {
            return base;
        }
        let Ok(executable) = (self.runtime.resolve_installation)().await else {
            let patch = json!({
                "installed": false,
                "message": "Set up Codex to get started.",
                "auth": { "status": "unauthenticated" },
            });
            return patched(base, patch);
        };
        let Some(saved) = self.read_saved().await else {
            let patch = json!({
                "installed": true,
                "version": executable.version,
                "message": "Sign in with ChatGPT to use Codex.",
                "auth": { "status": "unauthenticated" },
            });
            return patched(base, patch);
        };
        if !saved.shares_tokens() {
            let auth = json!({ "status": "unauthenticated", "label": "ChatGPT" });
            let patch = json!({
                "installed": true,
                "version": executable.version,
                "message": "Signed in with ChatGPT, but token sharing is disabled. Sign in again and enable token sharing, or use another provider.",
                "auth": with_email(auth, Some(&saved)),
            });
            return patched(base, patch);
        }
        match self.check_signed_in(&saved, &executable, &base).await {
            Ok(checked) => checked,
            Err(_) => self.failed_check(&executable, base).await,
        }
    }

    async fn check_signed_in(
        &self,
        saved: &CodexChatGptCredentials,
        executable: &CodexExecutable,
        base: &Map<String, Value>,
    ) -> Result<Map<String, Value>, String> {
        let auth = &self.runtime.auth;
        let managed_auth = json!({
            "subscriptionSharing": true,
            "profileId": saved.client_id,
            "status": "authenticated",
            "type": "chatgpt",
            "label": "ChatGPT",
        });
        let managed_auth = with_email(managed_auth, Some(saved));
        let scope = Scoped::make();
        let effective = resolve_runtime(&self.runtime, &scope)
            .await
            .map_err(|error| error.detail)?;
        let mut draft = check_codex_provider_status(
            &self.env.codex,
            &effective.config,
            None,
            &effective.environment,
            Some(managed_auth.clone()),
        )
        .await;
        let credentials = (auth.access)().await.map_err(|error| error.detail)?;
        // Another server can replace the saved profile while the native probe runs. Never send
        // that account's token with the launch profile's catalog labels.
        if (auth.profile_key)(&credentials) != effective.revision
            || (auth.profile_key)(saved) != effective.revision
        {
            return Err("The ChatGPT connection changed while checking Codex. Retry.".to_owned());
        }
        let native_models = match draft.get_mut("models").map(Value::take) {
            Some(Value::Array(models)) => models,
            _ => Vec::new(),
        };
        let mut models =
            (self.env.chat_gpt_models)(credentials.access_token, native_models).await?;
        for model in &mut models {
            let Some(capabilities) = model["capabilities"].as_object_mut() else {
                continue;
            };
            let descriptors = capabilities
                .entry("optionDescriptors")
                .or_insert_with(|| json!([]));
            if let Some(descriptors) = descriptors.as_array_mut() {
                descriptors.retain(|option| option["id"] != "serviceTier");
            }
        }
        if let Some(Value::Array(commands)) = draft.get_mut("slashCommands") {
            commands.retain(|command| command["name"] != "feedback");
        }
        if draft.get("version").is_none_or(Value::is_null) {
            draft.insert("version".to_owned(), json!(executable.version));
        }
        let patch = json!({
            "auth": managed_auth,
            "usageLimits": usage_limits(&base["checkedAt"]),
            "models": models,
        });
        Ok(patched(patched(draft, patch), self.common()))
    }

    async fn failed_check(
        &self,
        executable: &CodexExecutable,
        base: Map<String, Value>,
    ) -> Map<String, Value> {
        let current = self.read_saved().await;
        let sharing = current.as_ref().filter(|current| current.shares_tokens());
        let mut patch = json!({
            "installed": true,
            "version": executable.version,
            "message": "Could not check Codex right now. Retry, or reconnect in provider settings.",
        });
        let auth = match sharing {
            Some(current) => {
                patch["usageLimits"] = usage_limits(&base["checkedAt"]);
                json!({
                    "status": "authenticated",
                    "label": "ChatGPT",
                    "subscriptionSharing": true,
                    "profileId": current.client_id,
                })
            }
            None => json!({ "status": "unauthenticated", "label": "ChatGPT" }),
        };
        patch["auth"] = with_email(auth, current.as_ref());
        patched(base, patch)
    }
}

/// The failure of a run inside `withAccess`: its `detail`.
struct ProtectFailure(String);

impl From<ProviderSetupError> for ProtectFailure {
    fn from(error: ProviderSetupError) -> Self {
        Self(error.detail)
    }
}

/// `protect`.
fn protect(native: ProviderTextGeneration, controller: Controller) -> ProviderTextGeneration {
    native.map_runner(|run| {
        let protected: Runner = Arc::new(move |request: Request| {
            let (run, controller) = (Arc::clone(&run), controller.clone());
            Box::pin(async move {
                let operation = request.operation.as_str().to_owned();
                let scope = Scoped::make();
                let generated = controller.with_access(&scope.0, move |_| async move {
                    run(request)
                        .await
                        .map_err(|error| ProtectFailure(error.detail))
                });
                generated
                    .await
                    .map_err(|ProtectFailure(detail)| TextGenerationError {
                        operation,
                        detail,
                        cause: None,
                    })
            })
        });
        protected
    })
}

/// `makeManagedCodexProvider`, with the live snapshot that `ProviderInstance.snapshot` cannot
/// hold.
pub async fn make_managed_codex_provider(
    input: ProviderDriverCreateInput<CodexSettings>,
    env: CodexDriverEnv,
) -> Result<(ProviderInstance, DriverSnapshot<CodexSettings>), ProviderDriverError> {
    let instance_id = input.instance_id.clone();
    let failure = {
        let instance_id = instance_id.clone();
        move |detail: &str, cause: String| ProviderDriverError {
            driver: DRIVER_KIND.to_owned(),
            instance_id: instance_id.clone(),
            detail: detail.to_owned(),
            cause: Some(cause),
        }
    };
    let runtime = (env.make_codex_managed_runtime)(CodexManagedRuntimeOptions {
        instance_id: instance_id.clone(),
        enabled: input.enabled,
        config: input.config.clone(),
        environment: env.merge_environment(&input.environment),
    })
    .await?;
    let continuation_identity = codex_continuation_identity(&runtime.home_layout);
    let gateway = || make_codex_gateway_source(env.gateway.clone(), &instance_id, None);
    let check = Arc::new(ManagedCheck {
        env: env.clone(),
        instance_id: instance_id.clone(),
        enabled: input.enabled,
        config: input.config.clone(),
        runtime: runtime.clone(),
        gateway: gateway(),
    });
    let snapshot = make_driver_snapshot_with(
        DriverSnapshotInput {
            settings: input.config.clone(),
            identity: DriverIdentity::with_continuation(continuation_identity.clone(), &input),
            resolve_maintenance: manual_only_maintenance(DRIVER_KIND),
            initial: check.pending(),
            check: Arc::new(move || {
                let check = Arc::clone(&check);
                async move {
                    let draft = check.check().await;
                    let resolution = check.gateway.resolution().await;
                    with_codex_gateway_status(draft, resolution.as_ref())
                }
                .boxed()
            }),
            enrich_version_advisory: false,
        },
        DriverSnapshotHooks {
            have_settings_changed: Some(Arc::new(|_, _| false)),
            ..DriverSnapshotHooks::default()
        },
        &env.snapshot,
    )
    .await
    .map_err(|cause| failure("Could not prepare managed Codex.", cause))?;

    let controller = runtime.auth.controller.clone();
    let refresher = {
        let snapshot = Arc::downgrade(&snapshot);
        let states = controller.subscribe("managed-codex-snapshot");
        AbortOnDrop(tokio::spawn(async move {
            let mut states = std::pin::pin!(states);
            // Sign-out interrupts in-flight probes; keep listening for its later idle refresh.
            while let Some(state) = states.next().await {
                let settled = ["idle", "succeeded", "failed", "cancelled"];
                if !settled.contains(&state.phase.as_str()) {
                    continue;
                }
                let Some(snapshot) = snapshot.upgrade() else {
                    return;
                };
                snapshot.refresh().await;
            }
        }))
    };

    // Launch settings bind the refresh command to the signed-in profile. The registry already
    // wraps openSession in withAccess, so resolve without re-entering it.
    let codex_version = Arc::clone(&runtime.resolve_installation);
    let orchestration_adapter = (env.create_codex_adapter_v2)(
        input.clone(),
        CodexAdapterV2Options {
            on_usage_limits: apply_usage_limits(&snapshot),
            models: snapshot_models(&snapshot),
            resolve_runtime: Some(Arc::clone(&runtime.resolve)),
            compatibility: None,
            codex_version: Arc::new(move || {
                let executable = codex_version();
                async move { executable.await.ok().map(|executable| executable.version) }.boxed()
            }),
        },
    )
    .await
    .map_err(|cause| failure("Failed to build Codex orchestration adapter.", cause))?;

    let generation_runtime = runtime.clone();
    let native_generation = make_codex_text_generation(
        text_generation_settings(&input.config),
        None,
        Some(snapshot_models(&snapshot)),
        Some(Arc::new(move || {
            let runtime = generation_runtime.clone();
            async move {
                let scope = Scoped::make();
                let effective = resolve_runtime(&runtime, &scope)
                    .await
                    .map_err(|error| error.detail)?;
                Ok(TextGenerationRuntime {
                    config: text_generation_settings(&effective.config),
                    environment: effective.environment.into_iter().collect(),
                    lease: Some(Box::new(scope)),
                })
            }
            .boxed()
        })),
        Some(gateway()),
        env.text_generation.clone(),
    );

    let machine_snapshot = Arc::clone(&snapshot);
    let enabled = input.enabled;
    let codex = env.codex.clone();
    let instance = ProviderInstance {
        instance_id,
        driver_kind: DRIVER_KIND.to_owned(),
        continuation_identity,
        display_name: input.display_name,
        accent_color: input.accent_color,
        enabled,
        snapshot: snapshot_json(&snapshot).await,
        snapshot_for_cwd: Some(Box::new(move |cwd: &str| {
            // The refresher lives as long as this instance.
            let _ = &refresher;
            let (snapshot, runtime) = (Arc::clone(&machine_snapshot), runtime.clone());
            let (codex, failure, cwd) = (codex.clone(), failure.clone(), cwd.to_owned());
            async move {
                if !enabled {
                    return Ok(snapshot_json(&snapshot).await);
                }
                // Fail instead of returning machine inventory, which the registry would publish
                // as workspace inventory.
                let failure =
                    |cause| failure(&format!("Failed to probe Codex skills for '{cwd}'"), cause);
                let scope = Scoped::make();
                let effective = match resolve_runtime(&runtime, &scope).await {
                    Ok(effective) => effective,
                    // Signed-out snapshots have an empty inventory; a signed-in runtime failure
                    // must fail the scan.
                    Err(cause) => {
                        let machine = snapshot_json(&snapshot).await;
                        return if machine["auth"]["status"] == "unauthenticated" {
                            Ok(machine)
                        } else {
                            Err(failure(cause.detail))
                        };
                    }
                };
                let launch = CodexAppServerLaunch {
                    binary_path: effective.config.binary_path,
                    home_path: effective.config.home_path,
                    launch_args: effective.config.launch_args,
                    environment: effective.environment,
                };
                let skills = probe_codex_skills_for_cwd(&codex, &launch, &cwd)
                    .await
                    .map_err(|error| failure(error.to_string()))?;
                let mut machine = snapshot_json(&snapshot).await;
                machine["skills"] = json!(skills);
                Ok(machine)
            }
            .boxed()
        })),
        workspace_rescans: None,
        refresh_models: None,
        invalidate_caches: None,
        after_update: None,
        consume_reset_credit: None,
        orchestration_adapter,
        text_generation: Box::new(protect(native_generation, controller.clone())),
        auth: Some(Box::new(controller)),
        acp_session_management: None,
    };
    Ok((instance, snapshot))
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "codex_managed_provider_tests.rs"]
mod tests;
