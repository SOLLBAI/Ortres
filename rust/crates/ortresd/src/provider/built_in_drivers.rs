#![allow(dead_code)]
//! Port of `apps/server/src/provider/builtInDrivers.ts`: the two lists, and what turns a driver
//! of `ortres-provider` or `provider::drivers` into the one the instance registry calls.
//!
//! `BuiltInUsageReadersEnv` has no counterpart: `crate::usage_service` reads its sources from
//! `SummarySources`, in the order of [`BUILT_IN_USAGE_DRIVERS`].

use std::any::Any;
use std::sync::{Arc, LazyLock};

use futures::channel::oneshot;
use futures::future::{BoxFuture, FutureExt as _};
use futures::stream::{BoxStream, StreamExt as _};
use ortres_provider::provider_acp_registry::server_driver::{
    AcpRegistryDriverEnv, AcpRegistrySessionManagementService, AcpRegistrySnapshot,
    DRIVER_KIND as ACP_REGISTRY_DRIVER_KIND, create_acp_registry_provider_instance,
};
use ortres_provider::provider_core::custom_model_setting::deserialize_custom_models;
use ortres_provider::provider_core::server_adapter_driver::decode_config;
use ortres_provider::provider_core::server_driver as core;
use ortres_provider::provider_core::server_driver_snapshot::DriverSnapshot;
use ortres_provider::provider_core::server_errors as core_errors;
use ortres_provider::provider_core::server_managed_provider::MadeManagedServerProvider;
use ortres_provider::provider_core::server_provider_adapter::ProviderAdapterV2;
use ortres_provider::provider_core::server_snapshot::{
    ManagedServerProvider as _, ServerSettingsError,
};
use ortres_provider::provider_core::server_text_generation_operations::ProviderTextGeneration;
use ortres_provider::provider_cursor::server_adapter::CURSOR_DRIVER_KIND;
use ortres_provider::provider_cursor::server_driver::{CursorDriverEnv, create_cursor_instance};
use ortres_provider::provider_fx::server_acp_support::FX_DRIVER_KIND;
use ortres_provider::provider_fx::server_driver::{FxDriverEnv, create_fx_provider_instance};
use ortres_provider::provider_grok::server_acp_support::GROK_DRIVER_KIND;
use ortres_provider::provider_grok::server_driver::{GrokDriverEnv, create_grok_provider_instance};
use ortres_provider::provider_kiro::server_adapter::kiro_adapter::KIRO_PROVIDER;
use ortres_provider::provider_kiro::server_driver::{KiroDriverEnv, create_kiro_provider_instance};
use ortres_provider::provider_muse::server_adapter::MUSE_PROVIDER;
use ortres_provider::provider_muse::server_driver::{MuseDriverEnv, create_muse_provider_instance};
use ortres_provider::provider_noname::server_driver::{
    NoNameDriverEnv, create_no_name_provider_instance,
};
use ortres_provider::provider_noname::server_status::NONAME_DRIVER_KIND;
use ortres_provider::provider_omp::server::{
    OMP_FLAVOR, OMP_PROVIDER, OmpDriverEnv, decode_omp_settings, default_omp_config,
};
use ortres_provider::provider_opencode::server_adapter::OPENCODE_PROVIDER;
use ortres_provider::provider_opencode::server_adapter::active_open_code_turn::OPENCODE_FLAVOR;
use ortres_provider::provider_opencode::server_driver::{
    OpenCodeDriverEnv, create_open_code_provider_instance,
};
use ortres_provider::provider_opencode::settings::OpenCodeSettings;
use ortres_provider::provider_pi::server_adapter::PI_PROVIDER;
use ortres_provider::provider_pi::server_flavor::PI_FLAVOR;
use ortres_provider::server_driver::{PiDriverEnv, create_pi_provider_instance};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use super::codex_provider::{CodexSettings, CodexSetupMode};
use super::drivers::antigravity_driver::code::create_antigravity_provider_instance;
use super::drivers::antigravity_driver::{
    AntigravityDriverEnv, AntigravityDriverSettings, DRIVER_KIND as ANTIGRAVITY_DRIVER_KIND,
};
use super::drivers::claude_driver::{
    ClaudeDriverEnv, ClaudeDriverSettings, DRIVER_KIND as CLAUDE_DRIVER_KIND,
    create_claude_provider_instance,
};
use super::drivers::codex_driver::{CodexDriverEnv, create_codex_instance};
use super::errors::ProviderDriverError;
use super::provider_instance_registry::{
    AnyProviderDriver, ManagedServerProvider, PresentationField, ProviderDriverCreateInput,
    ProviderInstance, Scope, WorkspaceRescans,
};
use super::session_members::SessionMembers;
use crate::provider_sign_in::own_chat_gpt::OwnChatGpt;
use crate::server_settings_codec::schema::Schema;
use crate::server_settings_codec::{array, defaulted, flag, object, secret, text, trimmed};
use crate::settings_secret_value::SecretReferenceField;

const CODEX_DRIVER_KIND: &str = "codex";

/// `BuiltInDriversEnv`: the union there is resolved from one context, here each driver has the
/// environment its own constructor takes.
#[derive(Clone)]
pub struct BuiltInDriversEnv {
    pub codex: CodexDriverEnv,
    pub claude: ClaudeDriverEnv,
    pub cursor: CursorDriverEnv,
    pub grok: GrokDriverEnv,
    pub fx: FxDriverEnv,
    pub open_code: OpenCodeDriverEnv,
    pub antigravity: AntigravityDriverEnv,
    pub kiro: KiroDriverEnv,
    pub pi: PiDriverEnv,
    pub omp: OmpDriverEnv,
    pub no_name: NoNameDriverEnv,
    pub muse: MuseDriverEnv,
    pub acp_registry: AcpRegistryDriverEnv,
}

/// A driver before it has its environment, so that the lists can be read without one.
pub struct BuiltInDriver {
    pub driver_kind: &'static str,
    /// `metadata.hasDefaultInstance`.
    pub has_default_instance: Option<bool>,
    make: fn(&BuiltInDriversEnv) -> Arc<dyn AnyProviderDriver>,
}

const fn built_in(
    driver_kind: &'static str,
    make: fn(&BuiltInDriversEnv) -> Arc<dyn AnyProviderDriver>,
) -> BuiltInDriver {
    BuiltInDriver {
        driver_kind,
        has_default_instance: None,
        make,
    }
}

const CODEX: BuiltInDriver = built_in(CODEX_DRIVER_KIND, |env| {
    Arc::new(codex_driver(&env.codex, None))
});
const CLAUDE: BuiltInDriver = built_in(CLAUDE_DRIVER_KIND, |env| {
    Arc::new(claude_driver(&env.claude))
});
const CURSOR: BuiltInDriver = built_in(CURSOR_DRIVER_KIND, |env| {
    Arc::new(cursor_driver(&env.cursor))
});
const GROK: BuiltInDriver = built_in(GROK_DRIVER_KIND, |env| {
    Arc::new(driver(
        GROK_DRIVER_KIND,
        &env.grok,
        create_grok_provider_instance,
    ))
});
const FX: BuiltInDriver = built_in(FX_DRIVER_KIND, |env| {
    Arc::new(driver(FX_DRIVER_KIND, &env.fx, create_fx_provider_instance))
});
const OPEN_CODE: BuiltInDriver = built_in(OPENCODE_PROVIDER, |env| {
    Arc::new(open_code_driver(&env.open_code))
});
const ANTIGRAVITY: BuiltInDriver = built_in(ANTIGRAVITY_DRIVER_KIND, |env| {
    Arc::new(antigravity_driver(&env.antigravity))
});
const KIRO: BuiltInDriver = built_in(KIRO_PROVIDER, |env| {
    Arc::new(driver(
        KIRO_PROVIDER,
        &env.kiro,
        create_kiro_provider_instance,
    ))
});
const PI: BuiltInDriver = built_in(PI_PROVIDER, |env| {
    Arc::new(driver(PI_PROVIDER, &env.pi, |input, env| {
        create_pi_provider_instance(PI_FLAVOR, input, env)
    }))
});
const OMP: BuiltInDriver = built_in(OMP_PROVIDER, |env| Arc::new(omp_driver(&env.omp)));
const NO_NAME: BuiltInDriver = built_in(NONAME_DRIVER_KIND, |env| {
    Arc::new(no_name_driver(&env.no_name))
});
const MUSE: BuiltInDriver = built_in(MUSE_PROVIDER, |env| Arc::new(muse_driver(&env.muse)));
const ACP_REGISTRY: BuiltInDriver = BuiltInDriver {
    has_default_instance: Some(false),
    ..built_in(ACP_REGISTRY_DRIVER_KIND, |env| {
        Arc::new(acp_registry_driver(&env.acp_registry))
    })
};

pub static BUILT_IN_DRIVERS: [BuiltInDriver; 13] = [
    CODEX,
    CLAUDE,
    CURSOR,
    GROK,
    FX,
    OPEN_CODE,
    ANTIGRAVITY,
    KIRO,
    PI,
    OMP,
    NO_NAME,
    MUSE,
    ACP_REGISTRY,
];

/// Order matters: aggregation keeps the first duplicate record.
pub static BUILT_IN_USAGE_DRIVERS: [BuiltInDriver; 10] = [
    CLAUDE,
    CODEX,
    GROK,
    PI,
    OMP,
    OPEN_CODE,
    MUSE,
    ANTIGRAVITY,
    CURSOR,
    ACP_REGISTRY,
];

/// `BUILT_IN_DRIVERS` with its environment, as `ProviderInstanceRegistry` takes it.
pub fn built_in_drivers(env: &BuiltInDriversEnv) -> Vec<Arc<dyn AnyProviderDriver>> {
    BUILT_IN_DRIVERS
        .iter()
        .map(|driver| (driver.make)(env))
        .collect()
}

/// The environments of the drivers in a server without Node.
#[derive(Clone)]
pub struct DriversWithoutNodeEnv {
    pub codex: CodexDriverEnv,
    /// Its owners are those of `codex`.
    pub chat_gpt: OwnChatGpt,
    pub claude: ClaudeDriverEnv,
    pub cursor: CursorDriverEnv,
    pub grok: GrokDriverEnv,
    pub fx: FxDriverEnv,
    pub open_code: OpenCodeDriverEnv,
    pub antigravity: AntigravityDriverEnv,
    pub kiro: KiroDriverEnv,
    pub pi: PiDriverEnv,
    pub omp: OmpDriverEnv,
    pub no_name: NoNameDriverEnv,
    pub muse: MuseDriverEnv,
    pub acp_registry: AcpRegistryDriverEnv,
}

pub fn drivers_without_node(env: &DriversWithoutNodeEnv) -> Vec<Arc<dyn AnyProviderDriver>> {
    vec![
        Arc::new(codex_driver(&env.codex, Some(&env.chat_gpt))),
        Arc::new(claude_driver(&env.claude)),
        Arc::new(cursor_driver(&env.cursor)),
        Arc::new(driver(
            GROK_DRIVER_KIND,
            &env.grok,
            create_grok_provider_instance,
        )),
        Arc::new(driver(FX_DRIVER_KIND, &env.fx, create_fx_provider_instance)),
        Arc::new(open_code_driver(&env.open_code)),
        Arc::new(antigravity_driver(&env.antigravity)),
        Arc::new(driver(
            KIRO_PROVIDER,
            &env.kiro,
            create_kiro_provider_instance,
        )),
        Arc::new(driver(PI_PROVIDER, &env.pi, |input, env| {
            create_pi_provider_instance(PI_FLAVOR, input, env)
        })),
        Arc::new(omp_driver(&env.omp)),
        Arc::new(no_name_driver(&env.no_name)),
        Arc::new(muse_driver(&env.muse)),
        Arc::new(acp_registry_driver(&env.acp_registry)),
    ]
}

pub type RefreshUsage =
    Arc<dyn Fn() -> BoxFuture<'static, Option<Result<(), ServerSettingsError>>> + Send + Sync>;
pub type ConsumeResetCredit = Arc<
    dyn Fn(Option<String>) -> BoxFuture<'static, Result<String, ProviderDriverError>> + Send + Sync,
>;

/// `ProviderInstance.driver_members` of a built-in driver: the members of the TypeScript
/// `ProviderInstance` that the registry does not read.
pub struct BuiltInDriverMembers {
    pub continuation_identity: core::ProviderContinuationIdentity,
    pub orchestration_adapter: Arc<dyn ProviderAdapterV2>,
    pub text_generation: Arc<ProviderTextGeneration>,
    pub auth: Option<Box<dyn Any + Send + Sync>>,
    pub acp_session_management: Option<AcpRegistrySessionManagementService>,
    pub consume_reset_credit: Option<ConsumeResetCredit>,
    /// `snapshot.refreshUsage`; `None` where the provider has none.
    pub refresh_usage: RefreshUsage,
    pub sessions: SessionMembers,
}

/// What a driver made for one instance.
struct Created {
    instance: core::ProviderInstance,
    snapshot: ManagedServerProvider,
    refresh_usage: RefreshUsage,
    acp_session_management: Option<AcpRegistrySessionManagementService>,
    sessions: SessionMembers,
    /// Ends the snapshot's background work and its change streams.
    close: Box<dyn FnOnce() + Send>,
}

impl Created {
    fn new<Settings: Clone + Send + Sync + 'static>(
        instance: core::ProviderInstance,
        managed: &Arc<MadeManagedServerProvider<Settings>>,
    ) -> Self {
        let get = Arc::clone(managed);
        let refresh = Arc::clone(managed);
        let changes = Arc::clone(managed);
        let awaiting = Arc::clone(managed);
        let maintenance = Arc::clone(managed);
        let usage = Arc::clone(managed);
        let applying = Arc::clone(managed);
        let closing = Arc::clone(managed);
        Self {
            instance,
            snapshot: ManagedServerProvider {
                get_snapshot: Arc::new(move || {
                    let managed = Arc::clone(&get);
                    async move { json!(managed.get_snapshot().await) }.boxed()
                }),
                refresh: Arc::new(move || {
                    let managed = Arc::clone(&refresh);
                    async move { json!(managed.refresh().await) }.boxed()
                }),
                stream_changes: Arc::new(move || {
                    changes.changes().map(|snapshot| json!(snapshot)).boxed()
                }),
                is_awaiting_first_check: Some(Arc::new(move || {
                    let managed = Arc::clone(&awaiting);
                    async move { managed.is_awaiting_first_check().await == Some(true) }.boxed()
                })),
                resolve_maintenance: Arc::new(move |fresh| {
                    let managed = Arc::clone(&maintenance);
                    async move { managed.resolve_maintenance(fresh).await }.boxed()
                }),
            },
            refresh_usage: Arc::new(move || {
                let managed = Arc::clone(&usage);
                async move { managed.refresh_usage().await }.boxed()
            }),
            acp_session_management: None,
            sessions: SessionMembers {
                apply_usage_limits: Some(Arc::new(move |report| {
                    let managed = Arc::clone(&applying);
                    async move { managed.apply_usage_limits(report).await }.boxed()
                })),
                ..SessionMembers::default()
            },
            close: Box::new(move || closing.close()),
        }
    }
}

type CreateInstance<Config> = Box<
    dyn Fn(
            core::ProviderDriverCreateInput<Config>,
            Scope,
        ) -> BoxFuture<'static, Result<Created, core_errors::ProviderDriverError>>
        + Send
        + Sync,
>;

struct BuiltInProviderDriver<Config> {
    driver_kind: &'static str,
    secret_reference_fields: Vec<SecretReferenceField>,
    default_config: fn() -> Config,
    /// `configSchema`.
    decode: fn(&Value) -> Result<Config, String>,
    /// Reads what `decode` gave, after the registry has put the secrets in.
    from_decoded: fn(&Value) -> Result<Config, String>,
    create: CreateInstance<Config>,
}

fn driver_error(error: core_errors::ProviderDriverError) -> ProviderDriverError {
    ProviderDriverError {
        driver: error.driver,
        instance_id: error.instance_id,
        detail: error.detail,
        cause: error.cause,
    }
}

fn label(value: Option<String>) -> PresentationField {
    Arc::new(move || value.clone())
}

/// `Stream.fromQueue`: every report goes to one reader. It ends with `ended`.
fn workspace_rescans(
    reports: BoxStream<'static, String>,
    ended: impl Future<Output = ()> + Clone + Send + Sync + 'static,
) -> WorkspaceRescans {
    let reports = Arc::new(tokio::sync::Mutex::new(reports));
    Arc::new(move || {
        futures::stream::unfold(Arc::clone(&reports), |reports| async move {
            let cwd = reports.lock().await.next().await?;
            Some((cwd, reports))
        })
        .take_until(ended.clone())
        .boxed()
    })
}

impl<Config> AnyProviderDriver for BuiltInProviderDriver<Config>
where
    Config: Serialize + Send + Sync + 'static,
{
    fn driver_kind(&self) -> &str {
        self.driver_kind
    }

    fn secret_reference_fields(&self) -> &[SecretReferenceField] {
        &self.secret_reference_fields
    }

    fn decode_config(&self, config: &Value) -> Result<Value, String> {
        if !config.is_object() {
            return Err("Expected object".to_owned());
        }
        Ok(json!((self.decode)(config)?))
    }

    fn default_config(&self) -> Value {
        json!((self.default_config)())
    }

    fn create(
        &self,
        input: ProviderDriverCreateInput,
        scope: Scope,
    ) -> BoxFuture<'_, Result<ProviderInstance, ProviderDriverError>> {
        async move {
            let config =
                (self.from_decoded)(&input.config).map_err(|detail| ProviderDriverError {
                    driver: self.driver_kind.to_owned(),
                    instance_id: input.instance_id.clone(),
                    detail,
                    cause: None,
                })?;
            let input = core::ProviderDriverCreateInput {
                instance_id: input.instance_id,
                display_name: input.display_name,
                accent_color: input.accent_color,
                environment: input.environment,
                enabled: input.enabled,
                config,
                inference_server_id: input.inference_server_id,
            };
            let created = (self.create)(input, scope.clone())
                .await
                .map_err(driver_error)?;
            let (end, ended) = oneshot::channel::<()>();
            let close = created.close;
            scope
                .add_finalizer(move || async move {
                    close();
                    drop(end);
                })
                .await;
            let ended = ended.map(|_| ()).shared();
            let instance = created.instance;
            Ok(ProviderInstance {
                instance_id: instance.instance_id,
                driver_kind: instance.driver_kind,
                enabled: instance.enabled,
                display_name: label(instance.display_name),
                accent_color: label(instance.accent_color),
                snapshot: created.snapshot,
                snapshot_for_cwd: instance.snapshot_for_cwd.map(|read| {
                    Arc::new(move |cwd: &str| {
                        read(cwd)
                            .map(|snapshot| snapshot.map_err(driver_error))
                            .boxed()
                    }) as _
                }),
                workspace_rescans: instance
                    .workspace_rescans
                    .map(|reports| workspace_rescans(reports, ended)),
                refresh_models: instance.refresh_models.map(|refresh| {
                    Arc::new(move || refresh().map(|done| done.map_err(driver_error)).boxed()) as _
                }),
                invalidate_caches: instance.invalidate_caches,
                after_update: instance.after_update.map(|update| {
                    Arc::new(move || update().map(|done| done.map_err(driver_error)).boxed()) as _
                }),
                driver_members: Arc::new(BuiltInDriverMembers {
                    continuation_identity: instance.continuation_identity,
                    orchestration_adapter: instance.orchestration_adapter,
                    text_generation: instance.text_generation,
                    auth: instance.auth,
                    acp_session_management: created.acp_session_management,
                    consume_reset_credit: instance.consume_reset_credit.map(|consume| {
                        Arc::new(move |credit_id| {
                            consume(credit_id)
                                .map(|outcome| outcome.map_err(driver_error))
                                .boxed()
                        }) as _
                    }),
                    refresh_usage: created.refresh_usage,
                    sessions: created.sessions,
                }),
            })
        }
        .boxed()
    }
}

/// A driver whose snapshot is the one `makeManagedServerProvider` gave it.
fn driver<Config, Env, Creating>(
    driver_kind: &'static str,
    env: &Env,
    create: impl Fn(core::ProviderDriverCreateInput<Config>, Env) -> Creating + Send + Sync + 'static,
) -> BuiltInProviderDriver<Config>
where
    Config: Clone + Default + DeserializeOwned + Send + Sync + 'static,
    Env: Clone + Send + Sync + 'static,
    Creating: Future<
            Output = Result<
                (core::ProviderInstance, DriverSnapshot<Config>),
                core_errors::ProviderDriverError,
            >,
        > + Send
        + 'static,
{
    let env = env.clone();
    BuiltInProviderDriver {
        driver_kind,
        secret_reference_fields: Vec::new(),
        default_config: Config::default,
        decode: decode_config,
        from_decoded: decode_config,
        create: Box::new(move |input, _scope| {
            create(input, env.clone())
                .map(|made| made.map(|(instance, snapshot)| Created::new(instance, &snapshot)))
                .boxed()
        }),
    }
}

fn secret_field(field: &str) -> SecretReferenceField {
    SecretReferenceField {
        field: field.to_owned(),
        keyed: false,
    }
}

/// Decodes a struct that takes its settings already decoded. A refused value is named, not shown.
fn decode_contract<Config: DeserializeOwned>(
    schema: &Schema,
    config: &Value,
) -> Result<Config, String> {
    let mut decoded = schema.decode(config).ok_or_else(|| {
        let refused = schema.fields().iter().find(|field| {
            let value = config.get(field.name);
            value.is_some_and(|value| field.schema.decode(value).is_none())
        });
        refused.map_or_else(
            || "Expected object".to_owned(),
            |field| format!("Invalid value for '{}'", field.name),
        )
    })?;
    let models = deserialize_custom_models(&decoded["customModels"]);
    decoded["customModels"] = json!(models.map_err(|error| error.to_string())?);
    decode_config(&decoded)
}

/// `chat_gpt` where this process keeps the connection of a managed instance itself.
fn codex_driver(
    env: &CodexDriverEnv,
    chat_gpt: Option<&OwnChatGpt>,
) -> BuiltInProviderDriver<CodexSettings> {
    let (env, chat_gpt) = (env.clone(), chat_gpt.cloned());
    BuiltInProviderDriver {
        driver_kind: CODEX_DRIVER_KIND,
        secret_reference_fields: Vec::new(),
        default_config: Default::default,
        decode: decode_config,
        from_decoded: decode_config,
        create: Box::new(move |input, scope| {
            let (env, chat_gpt) = (env.clone(), chat_gpt.clone());
            async move {
                let is_managed = input.config.setup_mode == Some(CodexSetupMode::Managed);
                if let Some(chat_gpt) = chat_gpt.filter(|_| is_managed) {
                    let kept = chat_gpt.keep(&input.instance_id, &scope).await;
                    kept.map_err(|cause| core_errors::ProviderDriverError {
                        driver: CODEX_DRIVER_KIND.to_owned(),
                        instance_id: input.instance_id.clone(),
                        detail: "Could not prepare managed Codex.".to_owned(),
                        cause: Some(cause),
                    })?;
                }
                let made = create_codex_instance(input, env).await?;
                let mut created = Created::new(made.instance, &made.snapshot);
                created.sessions.managed_runtime = made.managed_runtime;
                created.sessions.reset_credit = made.reset_credit;
                Ok(created)
            }
            .boxed()
        }),
    }
}

/// `CLAUDE_AUTO_COMPACT_WINDOW_PATTERN`.
fn is_auto_compact_window(text: &str) -> bool {
    let digits = text.bytes().all(|byte| byte.is_ascii_digit());
    text.is_empty() || text == "1000000" || (digits && text.len() == 6 && !text.starts_with('0'))
}

/// `ClaudeSettings` of `packages/contracts/src/settings.ts`.
static CLAUDE_SETTINGS: LazyLock<Schema> = LazyLock::new(|| {
    let idle_compaction = Schema::Literals(&["default", "onReturn", "beforeCacheExpires", "off"]);
    object(vec![
        flag("enabled", false),
        defaulted("binaryPath", "claude", trimmed()),
        defaulted("homePath", "", trimmed()),
        defaulted("customModels", json!([]), array(Schema::Unknown)),
        defaulted("launchArgs", "", text()),
        defaulted(
            "autoCompactWindow",
            "",
            Schema::Trimmed(is_auto_compact_window),
        ),
        defaulted("idleCompaction", "default", idle_compaction),
    ])
});

pub(crate) fn decode_claude_settings(config: &Value) -> Result<ClaudeDriverSettings, String> {
    let mut settings: ClaudeDriverSettings = decode_contract(&CLAUDE_SETTINGS, config)?;
    if settings.binary_path.is_empty() {
        settings.binary_path = ClaudeDriverSettings::default().binary_path;
    }
    Ok(settings)
}

fn claude_driver(env: &ClaudeDriverEnv) -> BuiltInProviderDriver<ClaudeDriverSettings> {
    let env = env.clone();
    BuiltInProviderDriver {
        driver_kind: CLAUDE_DRIVER_KIND,
        secret_reference_fields: Vec::new(),
        default_config: Default::default,
        decode: decode_claude_settings,
        from_decoded: decode_config,
        create: Box::new(move |input, _scope| {
            let env = env.clone();
            async move {
                let made = create_claude_provider_instance(input, env).await?;
                let mut created = Created::new(made.instance, &made.snapshot);
                created.sessions.claude = Some(made.claude_sessions);
                created.sessions.reset_credit = Some(made.reset_credit);
                Ok(created)
            }
            .boxed()
        }),
    }
}

/// `AntigravitySettings` of `packages/contracts/src/settings.ts`.
static ANTIGRAVITY_SETTINGS: LazyLock<Schema> = LazyLock::new(|| {
    let auth_methods = Schema::Literals(&[
        "oauth-personal",
        "oauth-business",
        "gemini-api-key",
        "agent-platform",
    ]);
    object(vec![
        flag("enabled", false),
        defaulted("authMethod", "oauth-personal", auth_methods),
        secret("apiKey"),
        defaulted("gcpProject", "", trimmed()),
        defaulted("gcpLocation", "", trimmed()),
        defaulted("binaryPath", "", trimmed()),
        defaulted("customModels", json!([]), array(Schema::Unknown)),
    ])
});

pub(crate) fn decode_antigravity_settings(
    config: &Value,
) -> Result<AntigravityDriverSettings, String> {
    decode_contract(&ANTIGRAVITY_SETTINGS, config)
}

fn antigravity_driver(
    env: &AntigravityDriverEnv,
) -> BuiltInProviderDriver<AntigravityDriverSettings> {
    let env = env.clone();
    BuiltInProviderDriver {
        driver_kind: ANTIGRAVITY_DRIVER_KIND,
        secret_reference_fields: vec![secret_field("apiKey")],
        default_config: AntigravityDriverSettings::default,
        decode: decode_antigravity_settings,
        from_decoded: decode_config,
        create: Box::new(move |input, scope| {
            let env = env.clone();
            async move {
                let made = create_antigravity_provider_instance(input, env, &scope).await?;
                let mut created = Created::new(made.instance, &made.provider.snapshot);
                created.sessions.antigravity = Some(made.sessions);
                let provider = made.provider;
                created.snapshot.get_snapshot = Arc::new(move || {
                    let provider = Arc::clone(&provider);
                    async move { json!(provider.get_snapshot()) }.boxed()
                });
                Ok(created)
            }
            .boxed()
        }),
    }
}

/// `OpenCodeSettings` would trim the password that a secret provider gave.
pub(crate) fn open_code_settings_from_decoded(config: &Value) -> Result<OpenCodeSettings, String> {
    let mut settings: OpenCodeSettings = decode_config(config)?;
    if let Some(password) = config.get("serverPassword") {
        settings.server_password = password.clone();
    }
    Ok(settings)
}

fn open_code_driver(env: &OpenCodeDriverEnv) -> BuiltInProviderDriver<OpenCodeSettings> {
    BuiltInProviderDriver {
        secret_reference_fields: vec![secret_field("serverPassword")],
        from_decoded: open_code_settings_from_decoded,
        ..driver(OPENCODE_PROVIDER, env, |input, env| {
            create_open_code_provider_instance(OPENCODE_FLAVOR, input, env)
        })
    }
}

fn omp_driver(
    env: &OmpDriverEnv,
) -> BuiltInProviderDriver<ortres_provider::provider_pi::settings::PiSettings> {
    BuiltInProviderDriver {
        default_config: default_omp_config,
        decode: decode_omp_settings,
        from_decoded: decode_omp_settings,
        ..driver(OMP_PROVIDER, env, |input, env| {
            create_pi_provider_instance(OMP_FLAVOR, input, env)
        })
    }
}

fn cursor_driver(
    env: &CursorDriverEnv,
) -> BuiltInProviderDriver<ortres_provider::provider_cursor::settings::CursorSettings> {
    let env = env.clone();
    BuiltInProviderDriver {
        driver_kind: CURSOR_DRIVER_KIND,
        secret_reference_fields: Vec::new(),
        default_config: Default::default,
        decode: decode_config,
        from_decoded: decode_config,
        create: Box::new(move |input, _scope| {
            let env = env.clone();
            async move {
                let made = create_cursor_instance(input, env).await?;
                let mut created = Created::new(made.instance, &made.snapshot);
                created.sessions.cursor = Some(made.sessions);
                Ok(created)
            }
            .boxed()
        }),
    }
}

fn no_name_driver(
    env: &NoNameDriverEnv,
) -> BuiltInProviderDriver<ortres_provider::provider_noname::settings::NoNameSettings> {
    driver(NONAME_DRIVER_KIND, env, create_no_name_provider_instance)
}

fn muse_driver(
    env: &MuseDriverEnv,
) -> BuiltInProviderDriver<ortres_provider::provider_muse::settings::MuseSettings> {
    let env = env.clone();
    BuiltInProviderDriver {
        driver_kind: MUSE_PROVIDER,
        secret_reference_fields: Vec::new(),
        default_config: Default::default,
        decode: decode_config,
        from_decoded: decode_config,
        create: Box::new(move |input, _scope| {
            let env = env.clone();
            async move {
                let (instance, snapshot) = create_muse_provider_instance(input, env).await?;
                let mut created = Created::new(instance, &snapshot.managed);
                let snapshot = Arc::new(snapshot);
                let usage = Arc::clone(&snapshot);
                let reports = Arc::clone(&snapshot);
                created.snapshot.resolve_maintenance = Arc::new(move |fresh| {
                    let snapshot = Arc::clone(&snapshot);
                    async move { snapshot.resolve_maintenance(fresh).await }.boxed()
                });
                created.refresh_usage = Arc::new(move || {
                    let snapshot = Arc::clone(&usage);
                    async move { snapshot.refresh_usage().await }.boxed()
                });
                created.sessions.apply_usage_limits = Some(Arc::new(move |report| {
                    let snapshot = Arc::clone(&reports);
                    async move { snapshot.apply_usage_limits(report).await }.boxed()
                }));
                Ok(created)
            }
            .boxed()
        }),
    }
}

fn acp_registry_driver(
    env: &AcpRegistryDriverEnv,
) -> BuiltInProviderDriver<ortres_provider::settings::AcpRegistrySettings> {
    let env = env.clone();
    BuiltInProviderDriver {
        driver_kind: ACP_REGISTRY_DRIVER_KIND,
        secret_reference_fields: Vec::new(),
        default_config: Default::default,
        decode: decode_config,
        from_decoded: decode_config,
        create: Box::new(move |input, scope| {
            let env = env.clone();
            async move {
                let made = create_acp_registry_provider_instance(input, env).await?;
                let live = made.scope;
                scope
                    .add_finalizer(move || async move { live.close().await })
                    .await;
                let mut created = match &made.snapshot {
                    AcpRegistrySnapshot::Registry(snapshot) => {
                        Created::new(made.instance, snapshot)
                    }
                    AcpRegistrySnapshot::KiloServe(snapshot) => {
                        Created::new(made.instance, snapshot)
                    }
                };
                created.acp_session_management = made.session_management;
                if let Some(auth) = made.auth {
                    let refresh = created.snapshot.refresh;
                    // The lookup of the sign-in methods at creation may have failed.
                    created.snapshot.refresh = Arc::new(move || {
                        let (refreshing, auth) = (refresh(), auth.clone());
                        async move {
                            let snapshot = refreshing.await;
                            auth.controller.refresh_methods().await;
                            snapshot
                        }
                        .boxed()
                    });
                }
                Ok(created)
            }
            .boxed()
        }),
    }
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "built_in_drivers_tests.rs"]
pub(crate) mod tests;
