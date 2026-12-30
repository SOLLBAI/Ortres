#![allow(dead_code, clippy::type_complexity)]

//! Port of `packages/provider-cursor/src/server/driver.ts`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};

use futures::FutureExt;
use futures::future::{BoxFuture, Shared};
use serde_json::{Map, Value, json};

use super::server_adapter::cursor_projection_target::{
    CursorAdapterServices, CursorAdapterV2Options, make_cursor_adapter_v2,
};
use super::server_auth::{
    AccessSession, CursorAuth, CursorAuthOptions, LoginFn, SdkCredentialStore,
    StoredSdkCredentials, make_cursor_auth,
};
use super::server_credential_store::{
    Credentials, CursorCredentialStore, CursorCredentialStoreHandle,
};
use super::server_cursor_agent_sdk::cursor_agent_sdk_protocol_logger::CursorAgentSdkSendCallbacks;
use super::server_cursor_agent_sdk::{
    CursorAgentSdkOpenInput, CursorAgentSdkRun, CursorAgentSdkRunner, CursorAgentSdkRunnerError,
    CursorAgentSdkSendInput, CursorAgentSdkSession, CursorAgentSdkTextGenerateInput,
    CursorContextUsage, CursorSdkCall,
};
use super::server_cursor_usage_accounts::{CursorUsageAccounts, ProviderUsageScan, ScanInput};
use super::server_skills::probe_cursor_skills;
use super::server_status::{
    CursorAuthenticationType, CursorStatusServices, build_initial_cursor_provider_snapshot,
    check_cursor_provider_status, cursor_sdk_models,
};
use super::server_text_generation::{
    CursorTextGenerationOptions, CursorTextGenerationSdk, make_cursor_text_generation,
};
use super::server_usage_limits::{CursorUsageSettings, read_cursor_usage_limits};
use super::settings::CursorSettings;
use crate::cursor_models::{CursorSdkModel, cursor_rate_model};
use crate::provider_acp::server_adapter::acp_driver_services::provider_instance_variables;
use crate::provider_core::server_driver::{
    ProviderDriver, ProviderDriverCreateInput, ProviderDriverMetadata, ProviderInstance,
};
use crate::provider_core::server_driver_snapshot::{
    DriverIdentity, DriverSnapshot, DriverSnapshotInput, DriverSnapshotServices,
    make_driver_snapshot, manual_only_maintenance, snapshot_json,
};
use crate::provider_core::server_errors::ProviderDriverError;
use crate::provider_core::server_instance_environment::merge_provider_instance_environment;
use crate::provider_core::server_provider_auth_flow::{CredentialBinding, ProviderSetupError};
use crate::provider_core::server_snapshot::ManagedServerProvider;
use crate::provider_core::server_usage_limits::ServerProviderUsageLimits;
use crate::provider_failure::encode_uri_component;
use crate::server_cursor_sdk_catalog::CursorSdkCatalog;

const DRIVER_KIND: &str = "cursor";
const DISPLAY_NAME: &str = "Cursor";

/// `readCursorUsageLimits`.
pub type ReadCursorUsageLimits = Arc<
    dyn Fn(
            CursorUsageSettings,
            HashMap<String, String>,
        ) -> BoxFuture<'static, ServerProviderUsageLimits>
        + Send
        + Sync,
>;

/// `readCursorUsageLimits` against Cursor's own API.
pub fn live_cursor_usage_limits() -> ReadCursorUsageLimits {
    Arc::new(|settings, environment| {
        async move { read_cursor_usage_limits(&settings, &environment).await }.boxed()
    })
}

/// `makeCursorCredentialStore(instanceId, legacyFile)` with its `ProviderHost`, which is not
/// `Sync`.
pub type MakeCursorCredentialStore =
    Arc<dyn Fn(&str, Option<&str>) -> CursorCredentialStore + Send + Sync>;

/// `CursorDriverEnv`. What TypeScript takes from the JavaScript `@cursor/sdk` (`login`,
/// `text_generation_sdk`) is an input.
#[derive(Clone)]
pub struct CursorDriverEnv {
    /// `ProviderHost.paths.stateDir`.
    pub state_dir: String,
    pub make_cursor_credential_store: MakeCursorCredentialStore,
    /// The adapter's services; `runner` is the `CursorAgentSdkRunner`.
    pub adapter: CursorAdapterServices,
    pub snapshot: DriverSnapshotServices,
    pub cursor_sdk_catalog: CursorSdkCatalog,
    /// `Cursor.auth.login`; without it a sign-in fails.
    pub login: Option<LoginFn>,
    pub text_generation_sdk: Arc<dyn CursorTextGenerationSdk>,
    pub read_cursor_usage_limits: ReadCursorUsageLimits,
    /// `HostProcess.Environment`.
    pub host_environment: HashMap<String, String>,
    /// `HostProcess.HomeDirectory`.
    pub home: String,
    /// `Effect.logWarning`.
    pub log_warning: Arc<dyn Fn(&str, &str) + Send + Sync>,
}

type StoreFuture<'a, T> = BoxFuture<'a, Result<T, String>>;

/// `credentials.store` as the SDK's credential store.
struct InstanceCredentialStore(CursorCredentialStoreHandle);

impl SdkCredentialStore for InstanceCredentialStore {
    fn load(&self) -> StoreFuture<'_, Option<StoredSdkCredentials>> {
        let stored = self.0.load().map(|stored| StoredSdkCredentials {
            version: stored.version,
            backend_url: stored.backend_url,
            api_key: stored.api_key,
            created_at_ms: stored.created_at_ms,
            api_key_expires_at_ms: stored.api_key_expires_at_ms,
            email: stored.email,
        });
        std::future::ready(Ok(stored)).boxed()
    }

    fn save(&self, credentials: StoredSdkCredentials) -> StoreFuture<'_, ()> {
        let saved = self.0.save(&Credentials {
            version: credentials.version,
            backend_url: credentials.backend_url,
            api_key: credentials.api_key,
            created_at_ms: credentials.created_at_ms,
            api_key_expires_at_ms: credentials.api_key_expires_at_ms,
            email: credentials.email,
        });
        std::future::ready(saved).boxed()
    }

    fn clear(&self) -> StoreFuture<'_, ()> {
        let cleared = self.0.clear().map_err(|error| error.to_string());
        std::future::ready(cleared).boxed()
    }
}

/// The runner the adapter gets: a session opens with the account's key and closes when the
/// account signs in or out.
struct AccountRunner {
    runner: Arc<dyn CursorAgentSdkRunner>,
    auth: CursorAuth,
}

impl CursorAgentSdkRunner for AccountRunner {
    fn open(
        &self,
        mut input: CursorAgentSdkOpenInput,
    ) -> CursorSdkCall<Arc<dyn CursorAgentSdkSession>> {
        let (runner, auth) = (Arc::clone(&self.runner), self.auth.clone());
        async move {
            let credentials = auth.clone();
            let opened = auth
                .with_access(move |access| async move {
                    let api_key = credentials.require_api_key().await.map_err(|error| {
                        CursorAgentSdkRunnerError::new("open", error.to_string())
                    })?;
                    if let Value::Object(options) = &mut input.options {
                        options.insert("apiKey".to_owned(), json!(api_key));
                    }
                    let session = runner.open(input).await?;
                    let closing = Arc::clone(&session);
                    let close = async move { closing.close().await }.boxed().shared();
                    let finalizer = close.clone();
                    access.add_finalizer(move || finalizer.map(|_| ()).boxed());
                    Ok::<_, CursorAgentSdkRunnerError>(Arc::new(AccountSession {
                        session,
                        close,
                        access,
                    })
                        as Arc<dyn CursorAgentSdkSession>)
                })
                .await;
            opened.map_err(
                |cause| match cause.downcast::<CursorAgentSdkRunnerError>() {
                    Ok(error) => *error,
                    Err(cause) => CursorAgentSdkRunnerError::new("open", cause.to_string()),
                },
            )
        }
        .boxed()
    }

    fn assert_complete(&self) -> CursorSdkCall<()> {
        self.runner.assert_complete()
    }

    fn text_generate(
        &self,
        input: CursorAgentSdkTextGenerateInput,
    ) -> Option<CursorSdkCall<Value>> {
        self.runner.text_generate(input)
    }
}

/// `{ ...session, close }`: whoever closes it first, the SDK session closes once.
struct AccountSession {
    session: Arc<dyn CursorAgentSdkSession>,
    close: Shared<CursorSdkCall<()>>,
    access: Arc<AccessSession>,
}

impl CursorAgentSdkSession for AccountSession {
    fn agent_id(&self) -> String {
        self.session.agent_id()
    }

    fn send(
        &self,
        input: CursorAgentSdkSendInput,
        callbacks: CursorAgentSdkSendCallbacks,
    ) -> CursorSdkCall<Arc<dyn CursorAgentSdkRun>> {
        self.session.send(input, callbacks)
    }

    fn list_messages(&self) -> CursorSdkCall<Vec<Value>> {
        self.session.list_messages()
    }

    fn read_context_usage(&self) -> Option<CursorSdkCall<Option<CursorContextUsage>>> {
        self.session.read_context_usage()
    }

    fn run_checkpointed(&self, run_id: Option<String>) -> Option<CursorSdkCall<bool>> {
        self.session.run_checkpointed(run_id)
    }

    fn rewind_after_run(&self, run_id: String) -> Option<CursorSdkCall<()>> {
        self.session.rewind_after_run(run_id)
    }

    fn is_alive(&self) -> Option<bool> {
        self.session.is_alive()
    }

    fn close(&self) -> CursorSdkCall<()> {
        let (close, access) = (self.close.clone(), Arc::clone(&self.access));
        async move {
            let closed = close.await;
            // Sign-out must not keep a session that is already gone.
            access.close().await;
            closed
        }
        .boxed()
    }
}

/// The models of the last catalog that listed any.
#[derive(Default)]
struct Catalog {
    models: Vec<Value>,
    sdk_models: Vec<CursorSdkModel>,
}

type SharedCatalog = Arc<Mutex<Catalog>>;

fn lock(catalog: &SharedCatalog) -> MutexGuard<'_, Catalog> {
    catalog.lock().unwrap_or_else(PoisonError::into_inner)
}

/// `stampSnapshot` before `stampIdentity`.
fn stamp_auth(mut draft: Map<String, Value>, uses_api_key: bool) -> Map<String, Value> {
    draft.insert(
        "setup".to_owned(),
        json!({ "canAuthenticate": !uses_api_key, "canInstall": false }),
    );
    if let Some(Value::Object(auth)) = draft.get_mut("auth") {
        auth.insert("canLogout".to_owned(), json!(!uses_api_key));
    }
    draft
}

/// What `checkProvider` reads.
struct CheckCursor {
    auth: CursorAuth,
    settings: CursorSettings,
    environment: HashMap<String, String>,
    status: CursorStatusServices,
    read_cursor_usage_limits: ReadCursorUsageLimits,
    catalog: SharedCatalog,
}

impl CheckCursor {
    /// `checkProvider` before `stampIdentity`.
    async fn run(&self, checked_at: &str) -> Map<String, Value> {
        let mut environment = self.environment.clone();
        environment.remove("CURSOR_API_KEY");
        if let Ok(Some(api_key)) = self.auth.read_api_key().await {
            environment.insert("CURSOR_API_KEY".to_owned(), api_key);
        }
        let uses_api_key = self.auth.uses_api_key();
        let authentication_type = if uses_api_key {
            CursorAuthenticationType::ApiKey
        } else {
            CursorAuthenticationType::Browser
        };
        let mut snapshot = check_cursor_provider_status(
            &self.status,
            &self.settings,
            &environment,
            authentication_type,
            checked_at,
        )
        .await;
        if self.settings.enabled
            && snapshot["installed"] == true
            && snapshot["auth"]["status"] == "authenticated"
        {
            let settings = CursorUsageSettings {
                api_endpoint: self.settings.api_endpoint.clone(),
            };
            let usage_limits = (self.read_cursor_usage_limits)(settings, environment).await;
            snapshot.insert("usageLimits".to_owned(), json!(usage_limits));
        }
        // A failed check lists only custom models, so keep the last loaded catalog.
        if let Some(models) = snapshot["models"].as_array()
            && models.iter().any(|model| model["isCustom"] != true)
        {
            lock(&self.catalog).models.clone_from(models);
        }
        stamp_auth(snapshot, uses_api_key)
    }
}

/// `onChanged`: a sign-in counts once a check accepts it.
async fn verify_sign_in(
    snapshot: Option<DriverSnapshot<CursorSettings>>,
    instance_id: String,
    signed_in: bool,
) -> Result<(), ProviderSetupError> {
    let Some(snapshot) = snapshot else {
        return Ok(());
    };
    let provider = json!(snapshot.refresh().await);
    if !signed_in || provider["auth"]["status"] == "authenticated" {
        return Ok(());
    }
    Err(ProviderSetupError {
        instance_id,
        operation: "start".to_owned(),
        detail: provider["message"]
            .as_str()
            .unwrap_or("Could not verify the Cursor sign-in. Try again.")
            .to_owned(),
        cause: None,
    })
}

fn legacy_credential_file(state_dir: &str, instance_id: &str) -> PathBuf {
    Path::new(state_dir)
        .join("provider-auth")
        .join(encode_uri_component(instance_id))
        .join("cursor.json")
}

/// What the sessions of an instance need when they run outside its own adapter.
#[derive(Clone)]
pub struct CursorSessions {
    /// `{ models, sdkModels }` of the last catalog that listed any.
    pub catalog: Arc<dyn Fn() -> Value + Send + Sync>,
    /// Refuses while the account signs in or out. Never logged.
    pub api_key: Arc<dyn Fn() -> ApiKeyFuture + Send + Sync>,
}

pub type ApiKeyFuture = BoxFuture<'static, Result<String, ProviderSetupError>>;

pub struct CreatedCursorInstance {
    pub instance: ProviderInstance,
    /// The live one, which `instance.snapshot` cannot hold.
    pub snapshot: DriverSnapshot<CursorSettings>,
    pub sessions: CursorSessions,
}

pub async fn create_cursor_provider_instance(
    input: ProviderDriverCreateInput<CursorSettings>,
    env: CursorDriverEnv,
) -> Result<(ProviderInstance, DriverSnapshot<CursorSettings>), ProviderDriverError> {
    let created = create_cursor_instance(input, env).await?;
    Ok((created.instance, created.snapshot))
}

/// `CursorDriver.create`.
pub async fn create_cursor_instance(
    input: ProviderDriverCreateInput<CursorSettings>,
    env: CursorDriverEnv,
) -> Result<CreatedCursorInstance, ProviderDriverError> {
    let process_env = merge_provider_instance_environment(
        Some(&provider_instance_variables(&input.environment)),
        &env.host_environment,
        &env.home,
        &env.adapter.platform,
    );
    let display_name = input
        .display_name
        .clone()
        .unwrap_or_else(|| DISPLAY_NAME.to_owned());
    let identity = DriverIdentity::new(
        DRIVER_KIND,
        &ProviderDriverCreateInput {
            display_name: Some(display_name.clone()),
            ..input.clone()
        },
    );
    let effective_config = CursorSettings {
        enabled: input.enabled,
        ..input.config.clone()
    };
    let legacy_file = legacy_credential_file(&env.state_dir, &input.instance_id);
    let credentials = (env.make_cursor_credential_store)(
        &input.instance_id,
        Some(&legacy_file.to_string_lossy()),
    );

    let live_snapshot: Arc<OnceLock<Weak<_>>> = Arc::default();
    let auth = make_cursor_auth(CursorAuthOptions {
        instance_id: input.instance_id.clone(),
        display_name,
        enabled: input.enabled,
        api_key: process_env.get("CURSOR_API_KEY").cloned(),
        store: Arc::new(InstanceCredentialStore(credentials.store)),
        credential_binding: Some(CredentialBinding {
            owner: credentials.binding.owner,
            key: credentials.binding.key,
        }),
        on_changed: {
            let live_snapshot = Arc::clone(&live_snapshot);
            let instance_id = input.instance_id.clone();
            Arc::new(move |signed_in| {
                // Weak: the snapshot's own check holds this account.
                let snapshot = live_snapshot.get().and_then(Weak::upgrade);
                verify_sign_in(snapshot, instance_id.clone(), signed_in).boxed()
            })
        },
        login: env.login.clone(),
        log_warning: Some(Arc::clone(&env.log_warning)),
    });
    let uses_api_key = auth.uses_api_key();

    let catalog = SharedCatalog::default();
    let get_models = {
        let catalog = Arc::clone(&catalog);
        Arc::new(move || lock(&catalog).models.clone())
    };
    let get_sdk_models = {
        let catalog = Arc::clone(&catalog);
        Arc::new(move || lock(&catalog).sdk_models.clone())
    };
    let sessions = CursorSessions {
        catalog: {
            let catalog = Arc::clone(&catalog);
            Arc::new(move || {
                let catalog = lock(&catalog);
                json!({ "models": catalog.models, "sdkModels": catalog.sdk_models })
            })
        },
        api_key: {
            let auth = auth.clone();
            Arc::new(move || {
                let auth = auth.clone();
                async move { auth.require_api_key().await }.boxed()
            })
        },
    };
    let sdk_runner = Arc::clone(&env.adapter.runner);
    let orchestration_adapter = make_cursor_adapter_v2(
        CursorAdapterV2Options {
            instance_id: input.instance_id.clone(),
            environment: process_env.clone(),
            get_models: Some(get_models.clone()),
            get_sdk_models: Some(get_sdk_models.clone()),
        },
        CursorAdapterServices {
            runner: Arc::new(AccountRunner {
                runner: Arc::clone(&sdk_runner),
                auth: auth.clone(),
            }),
            ..env.adapter.clone()
        },
    );
    let text_generation = make_cursor_text_generation(CursorTextGenerationOptions {
        enabled: effective_config.enabled,
        environment: Some(process_env.clone()),
        resolve_api_key: {
            let auth = auth.clone();
            Some(Arc::new(move || {
                let auth = auth.clone();
                async move { auth.require_api_key().await }.boxed()
            }))
        },
        auth: Some(auth.clone()),
        get_models: Some(get_models),
        get_sdk_models: Some(get_sdk_models),
        sdk_runner: Some(sdk_runner),
        sdk: Arc::clone(&env.text_generation_sdk),
        home_directory: PathBuf::from(&env.home),
    });

    let check = Arc::new(CheckCursor {
        auth: auth.clone(),
        settings: effective_config.clone(),
        environment: process_env.clone(),
        status: CursorStatusServices {
            read_catalog: {
                let read = Arc::clone(&env.cursor_sdk_catalog.read);
                let catalog = Arc::clone(&catalog);
                Arc::new(move |api_key| {
                    let (snapshot, catalog) = (read(api_key), Arc::clone(&catalog));
                    async move {
                        let snapshot = snapshot.await?;
                        if !snapshot.models.is_empty() {
                            lock(&catalog).sdk_models = cursor_sdk_models(&snapshot.models);
                        }
                        Ok(snapshot)
                    }
                    .boxed()
                })
            },
            sleep: Arc::clone(&env.snapshot.commands.sleep),
            log_warning: Arc::clone(&env.log_warning),
        },
        read_cursor_usage_limits: Arc::clone(&env.read_cursor_usage_limits),
        catalog,
    });
    let snapshot = make_driver_snapshot(
        DriverSnapshotInput {
            settings: effective_config.clone(),
            identity: identity.clone(),
            resolve_maintenance: manual_only_maintenance(DRIVER_KIND),
            initial: stamp_auth(
                build_initial_cursor_provider_snapshot(
                    &effective_config,
                    &(env.snapshot.now_iso)(),
                ),
                uses_api_key,
            ),
            check: {
                let now_iso = Arc::clone(&env.snapshot.now_iso);
                Arc::new(move || {
                    let (check, checked_at) = (Arc::clone(&check), now_iso());
                    async move { check.run(&checked_at).await }.boxed()
                })
            },
            enrich_version_advisory: false,
        },
        &env.snapshot,
    )
    .await
    .map_err(|cause| ProviderDriverError {
        driver: DRIVER_KIND.to_owned(),
        instance_id: input.instance_id.clone(),
        detail: "Failed to build Cursor snapshot.".to_owned(),
        cause: Some(cause),
    })?;
    // Set once, right here.
    let _ = live_snapshot.set(Arc::downgrade(&snapshot));

    let enabled = effective_config.enabled;
    let machine_snapshot = Arc::clone(&snapshot);
    let instance_id = input.instance_id.clone();
    let skill_environment: Arc<Vec<(String, Option<String>)>> = Arc::new(
        process_env
            .into_iter()
            .map(|(name, value)| (name, Some(value)))
            .collect(),
    );
    let instance = ProviderInstance {
        instance_id: input.instance_id,
        driver_kind: DRIVER_KIND.to_owned(),
        continuation_identity: identity.continuation,
        display_name: input.display_name,
        accent_color: input.accent_color,
        enabled: input.enabled,
        snapshot: snapshot_json(&snapshot).await,
        snapshot_for_cwd: Some(Box::new(move |cwd: &str| {
            let snapshot = Arc::clone(&machine_snapshot);
            let environment = Arc::clone(&skill_environment);
            let (cwd, instance_id) = (cwd.to_owned(), instance_id.clone());
            async move {
                let mut machine_snapshot = snapshot_json(&snapshot).await;
                if enabled {
                    let folder = cwd.clone();
                    let probed = tokio::task::spawn_blocking(move || {
                        probe_cursor_skills(Some(&folder), &environment)
                            .map_err(|error| error.to_string())
                    })
                    .await
                    .unwrap_or_else(|error| Err(error.to_string()));
                    let skills = probed.map_err(|cause| ProviderDriverError {
                        driver: DRIVER_KIND.to_owned(),
                        instance_id,
                        detail: format!("Failed to discover Cursor skills for '{cwd}'"),
                        cause: Some(cause),
                    })?;
                    machine_snapshot["skills"] = json!(skills);
                }
                Ok(machine_snapshot)
            }
            .boxed()
        })),
        workspace_rescans: None,
        refresh_models: None,
        invalidate_caches: None,
        after_update: None,
        consume_reset_credit: None,
        orchestration_adapter: Arc::new(orchestration_adapter),
        text_generation: Arc::new(text_generation),
        auth: Some(Box::new(auth.controller)),
        acp_session_management: None,
    };
    Ok(CreatedCursorInstance {
        instance,
        snapshot,
        sessions,
    })
}

/// `CursorDriver.usage`; its `kind` is "scan".
pub struct CursorUsageScan {
    pub provider: &'static str,
    pub rate_model: fn(&str) -> String,
}

impl CursorUsageScan {
    /// `now_ms` is `Clock.currentTimeMillis`.
    pub async fn scan(
        &self,
        accounts: &CursorUsageAccounts,
        input: &ScanInput,
        now_ms: f64,
    ) -> Vec<ProviderUsageScan> {
        accounts.scan(input, now_ms).await
    }
}

/// `CursorDriver`.
pub fn cursor_driver(env: CursorDriverEnv) -> ProviderDriver<CursorSettings> {
    ProviderDriver::new(
        DRIVER_KIND.to_owned(),
        ProviderDriverMetadata {
            display_name: DISPLAY_NAME.to_owned(),
            supports_multiple_instances: Some(true),
            has_default_instance: None,
        },
        json!(CursorSettings::default()),
        Box::new(CursorSettings::default),
        Box::new(move |input| {
            let env = env.clone();
            async move { Ok(create_cursor_provider_instance(input, env).await?.0) }.boxed()
        }),
        Some(Box::new(CursorUsageScan {
            provider: DRIVER_KIND,
            rate_model: cursor_rate_model,
        })),
    )
}

#[cfg(test)]
#[path = "driver_tests.rs"]
mod driver_tests;
