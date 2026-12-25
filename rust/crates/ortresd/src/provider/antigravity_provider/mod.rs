#![allow(dead_code, clippy::result_large_err, clippy::type_complexity)]

//! Port of `apps/server/src/provider/AntigravityProvider.ts` lines 1–457 (part 1): the model
//! catalog, the published state, the health check, the usage read and `onSessionStarted`.
//! The other `AntigravityProvider` callbacks (lines 458–590) belong to part 2.

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use futures::FutureExt;
use futures::StreamExt;
use futures::future::BoxFuture;
use ortres_provider::acp_session_config::parse_session_mode_state;
use ortres_provider::provider_core::server_maintenance::ProviderMaintenanceCapabilities;
use ortres_provider::provider_core::server_managed_provider::{
    MadeManagedServerProvider, ManagedProviderHost, ManagedServerProviderInput, RefreshOnInterval,
    make_managed_server_provider,
};
use ortres_provider::provider_core::server_snapshot::ManagedServerProvider;
use ortres_provider::provider_core::server_snapshot::{ServerProvider, ServerSettingsError};
use ortres_provider::provider_core::server_snapshot_probe::{
    BuildServerProviderInput, ProviderProbeResult, ServerProviderPresentation, Sleep,
    build_server_provider, timeout_option,
};
use ortres_provider::provider_core::server_usage_limits::{
    ResolveUsageLimitsAfterProbeInput, ServerProviderUsageLimits, resolve_usage_limits_after_probe,
};
use ortres_provider::server_session_config::acp_provider_option_descriptors;
use ortres_provider::server_status::resolve_provider_probe_timeout_ms;
use ortres_shared::js_text::js_trim;
use ortres_shared::server_settings::ANTIGRAVITY_DEFAULT_MODEL;
use serde_json::{Map, Value, json};
use tokio::sync::watch;
use tokio::task::{JoinHandle, JoinSet};

use crate::antigravity_callback::ProviderSetupError;
// `provider::acp` is private to `provider`; the text helper reaches these through here.
pub(crate) use super::acp::antigravity_acp_support::{
    AntigravityModelRuntime, antigravity_thinking_config, apply_antigravity_acp_model_selection,
};

pub const MAX_WORKSPACE_SNAPSHOTS: usize = 32;
const HEALTH_CHECK_TIMEOUT_MS: u64 = 90_000;
const SIGN_IN_MESSAGE: &str = "Sign in with Google to use Antigravity.";
const AUTH_UNCHECKED_MESSAGE: &str =
    "Antigravity is installed. Google account access is not checked yet.";
pub const RUNTIME_MODES_WITHOUT_AUTO: [&str; 3] =
    ["approval-required", "auto-accept-edits", "full-access"];

tokio::task_local! {
    // Set while a finished quota read republishes, so that health check does not read again.
    static PUBLISHING_USAGE: ();
}

/// Runs `run` as the publication of a finished quota read.
pub(crate) async fn publishing_usage<T>(run: impl Future<Output = T>) -> T {
    PUBLISHING_USAGE.scope((), run).await
}

fn is_publishing_usage() -> bool {
    PUBLISHING_USAGE.try_with(|()| ()).is_ok()
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn text<'a>(value: &'a Value, key: &str) -> Option<&'a str> {
    value.get(key).and_then(Value::as_str)
}

fn list<'a>(value: &'a Value, key: &str) -> Option<&'a [Value]> {
    value.get(key).and_then(Value::as_array).map(Vec::as_slice)
}

/// Thinking options each model reported when selected; `None` means it has none.
pub type AntigravityThinkingLevels = HashMap<String, Option<Value>>;

fn empty_model_capabilities() -> Value {
    json!({ "optionDescriptors": [] })
}

fn thinking_capabilities(config: Option<&Value>) -> Value {
    let descriptor = config.and_then(|config| {
        acp_provider_option_descriptors(Some(std::slice::from_ref(config)), None)
            .into_iter()
            .next()
    });
    match descriptor.map(|descriptor| json!(descriptor)) {
        Some(descriptor) if text(&descriptor, "type") == Some("select") => {
            json!({ "optionDescriptors": [descriptor] })
        }
        _ => empty_model_capabilities(),
    }
}

/// `buildAntigravityModelsFromSession`. `setup` is a session setup result, or its
/// `configOptions` and `models`.
pub fn build_antigravity_models_from_session(
    setup: &Value,
    thinking_levels: &AntigravityThinkingLevels,
) -> Vec<Value> {
    let config_options = list(setup, "configOptions");
    let config = config_options.and_then(|options| {
        options.iter().find(|option| {
            text(option, "id") == Some("model") || text(option, "category") == Some("model")
        })
    });
    let select = config.filter(|config| text(config, "type") == Some("select"));
    let models = setup.get("models");
    let current_value = match select {
        Some(config) => text(config, "currentValue"),
        None => models.and_then(|models| text(models, "currentModelId")),
    };
    let entries: Vec<(&str, &str)> = match (select, config) {
        (Some(select), _) => list(select, "options")
            .unwrap_or_default()
            .iter()
            .flat_map(|entry| match list(entry, "options") {
                Some(grouped) if entry.get("value").is_none() => grouped.iter().collect(),
                _ => vec![entry],
            })
            .filter_map(|entry| Some((text(entry, "value")?, text(entry, "name")?)))
            .collect(),
        (None, None) => models
            .and_then(|models| list(models, "availableModels"))
            .unwrap_or_default()
            .iter()
            .filter_map(|model| Some((text(model, "modelId")?, text(model, "name")?)))
            .collect(),
        (None, Some(_)) => Vec::new(),
    };
    let current_thinking = antigravity_thinking_config(config_options);
    let mut seen = HashSet::new();
    // The agent can list two IDs under one name; label the later ones so the picker tells them
    // apart.
    let mut names = HashSet::new();
    entries
        .into_iter()
        .filter_map(|(value, entry_name)| {
            if js_trim(value).is_empty() || !seen.insert(value) {
                return None;
            }
            let base_name = if js_trim(entry_name).is_empty() {
                value
            } else {
                entry_name
            };
            let name = if names.contains(base_name) {
                format!("{base_name} ({value})")
            } else {
                base_name.to_owned()
            };
            names.insert(base_name);
            let is_current = current_value == Some(value);
            let observed = if is_current {
                current_thinking
            } else {
                thinking_levels.get(value).and_then(Option::as_ref)
            };
            let mut model = Map::new();
            model.insert("slug".to_owned(), json!(value));
            model.insert("name".to_owned(), json!(name));
            model.insert("isCustom".to_owned(), json!(false));
            if is_current {
                model.insert("isDefault".to_owned(), json!(true));
                model.insert("aliases".to_owned(), json!([ANTIGRAVITY_DEFAULT_MODEL]));
            }
            // Levels differ per model; an unobserved model reports none so the registry keeps
            // its cached ones.
            model.insert("capabilities".to_owned(), thinking_capabilities(observed));
            Some(Value::Object(model))
        })
        .collect()
}

/// `nativeCommands`: the agent's `AvailableCommand`s as slash commands.
pub(crate) fn native_commands(commands: &[Value]) -> Vec<Value> {
    let mut seen = HashSet::new();
    commands
        .iter()
        .filter_map(|command| {
            let name = text(command, "name")?;
            if js_trim(name).is_empty() || !seen.insert(name) {
                return None;
            }
            let mut result = Map::new();
            result.insert("name".to_owned(), json!(name));
            let description = js_trim(text(command, "description").unwrap_or_default());
            if !description.is_empty() {
                result.insert("description".to_owned(), json!(description));
            }
            let hint = command
                .get("input")
                .and_then(|input| text(input, "hint"))
                .map(js_trim)
                .filter(|hint| !hint.is_empty());
            if let Some(hint) = hint {
                result.insert("input".to_owned(), json!({ "hint": hint }));
            }
            Some(Value::Object(result))
        })
        .collect()
}

/// The `AcpError | ProviderSetupError` a health check fails with, as far as it is read.
#[derive(Debug, Clone, PartialEq)]
pub enum AntigravityProbeError {
    Setup(ProviderSetupError),
    /// `AcpSpawnError`; `command_missing` when its cause is a missing command (`ENOENT`).
    Spawn {
        command_missing: bool,
    },
    /// Any other `AcpError`.
    Acp,
}

fn is_missing_installation(error: &AntigravityProbeError) -> bool {
    match error {
        AntigravityProbeError::Spawn { command_missing } => *command_missing,
        AntigravityProbeError::Setup(error) => {
            let detail = error.detail.to_lowercase();
            error.operation == "resolve"
                && [
                    "not installed",
                    "missing",
                    "incomplete",
                    "changed on disk",
                    "does not publish",
                ]
                .iter()
                .any(|phrase| detail.contains(phrase))
        }
        AntigravityProbeError::Acp => false,
    }
}

/// `AntigravityProviderState`; the typed usage report is kept beside the draft.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AntigravityProviderState {
    pub(crate) draft: Map<String, Value>,
    pub(crate) usage_limits: Option<ServerProviderUsageLimits>,
    pub(crate) auth_revision: u64,
}

#[derive(Debug, Clone)]
pub struct AntigravityAuthLabel {
    pub auth_type: String,
    pub label: String,
}

/// `AntigravityProviderOptions`, with the `enabled` setting it is made with.
#[derive(Clone)]
pub struct AntigravityProviderOptions {
    pub enabled: bool,
    pub environment: HashMap<String, String>,
    pub stamp_identity: Arc<dyn Fn(Map<String, Value>) -> ServerProvider + Send + Sync>,
    /// The `initialize` response.
    pub probe:
        Arc<dyn Fn() -> BoxFuture<'static, Result<Value, AntigravityProbeError>> + Send + Sync>,
    pub supports_text_generation: Arc<dyn Fn() -> BoxFuture<'static, bool> + Send + Sync>,
    pub probe_usage:
        Option<Arc<dyn Fn() -> BoxFuture<'static, ServerProviderUsageLimits> + Send + Sync>>,
    pub clear_usage: Option<Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>>,
    pub auth: Option<AntigravityAuthLabel>,
    /// Modes the last session advertised, saved because initialize alone does not report them.
    pub remembered_runtime_modes: Option<Vec<String>>,
    pub remember_runtime_modes:
        Option<Arc<dyn Fn(Vec<String>) -> BoxFuture<'static, ()> + Send + Sync>>,
    pub now_iso: Arc<dyn Fn() -> String + Send + Sync>,
    pub sleep: Sleep,
}

/// Auto is offered only where the session advertises agy's own Auto; elsewhere it runs
/// Supervised.
fn antigravity_runtime_modes(session_setup_result: &Value) -> Vec<String> {
    let offers_auto = parse_session_mode_state(session_setup_result)
        .is_some_and(|state| state.available_modes.iter().any(|mode| mode.id == "auto"));
    let modes: &[&str] = if offers_auto {
        &[
            "approval-required",
            "auto-accept-edits",
            "auto",
            "full-access",
        ]
    } else {
        &RUNTIME_MODES_WITHOUT_AUTO
    };
    modes.iter().map(|mode| (*mode).to_owned()).collect()
}

fn usage_limits_json(limits: &ServerProviderUsageLimits) -> Value {
    let windows: Vec<Value> = limits
        .windows
        .iter()
        .map(|window| {
            let mut value = Map::new();
            value.insert("id".to_owned(), json!(window.id));
            value.insert("kind".to_owned(), json!(window.kind));
            value.insert("label".to_owned(), json!(window.label));
            value.insert("usedPercent".to_owned(), json!(window.used_percent));
            if let Some(minutes) = window.window_duration_mins {
                value.insert("windowDurationMins".to_owned(), json!(minutes));
            }
            if let Some(resets_at) = &window.resets_at {
                value.insert("resetsAt".to_owned(), json!(resets_at));
            }
            if let Some(model_ids) = &window.model_ids {
                value.insert("modelIds".to_owned(), json!(model_ids));
            }
            if let Some(provider_ids) = &window.provider_ids {
                value.insert("providerIds".to_owned(), json!(provider_ids));
            }
            Value::Object(value)
        })
        .collect();
    let mut value = Map::new();
    value.insert("checkedAt".to_owned(), json!(limits.checked_at));
    value.insert("windows".to_owned(), Value::Array(windows));
    if let Some(zero_spend_cap) = limits.zero_spend_cap {
        value.insert("zeroSpendCap".to_owned(), json!(zero_spend_cap));
    }
    if let Some(fingerprint) = &limits.credential_fingerprint {
        value.insert("credentialFingerprint".to_owned(), json!(fingerprint));
    }
    if let Some(credits) = &limits.reset_credits {
        let mut block = Map::new();
        block.insert("availableCount".to_owned(), json!(credits.available_count));
        if let Some(expires_at) = &credits.next_expires_at {
            block.insert("nextExpiresAt".to_owned(), json!(expires_at));
        }
        if let Some(credit_id) = &credits.next_credit_id {
            block.insert("nextCreditId".to_owned(), json!(credit_id));
        }
        if let Some(options) = &credits.options {
            let options: Vec<Value> = options
                .iter()
                .map(|option| {
                    let mut value = json!({
                        "creditId": option.credit_id,
                        "label": option.label,
                        "description": option.description,
                        "availableCount": option.available_count,
                    });
                    if let Some(expires_at) = &option.expires_at {
                        value["expiresAt"] = json!(expires_at);
                    }
                    value
                })
                .collect();
            block.insert("options".to_owned(), Value::Array(options));
        }
        value.insert("resetCredits".to_owned(), Value::Object(block));
    }
    if let Some(external) = &limits.external_usage {
        value.insert(
            "externalUsage".to_owned(),
            json!({ "label": external.label, "url": external.url }),
        );
    }
    if let Some(unavailable) = &limits.unavailable {
        let mut block = Map::new();
        block.insert("reason".to_owned(), json!(unavailable.reason));
        if let Some(message) = &unavailable.message {
            block.insert("message".to_owned(), json!(message));
        }
        value.insert("unavailable".to_owned(), Value::Object(block));
    }
    Value::Object(value)
}

impl AntigravityProviderState {
    /// The draft as published.
    pub(crate) fn published(&self) -> Map<String, Value> {
        let mut draft = self.draft.clone();
        if let Some(limits) = &self.usage_limits {
            draft.insert("usageLimits".to_owned(), usage_limits_json(limits));
        }
        draft
    }

    fn auth_status(&self) -> Option<&str> {
        self.draft.get("auth").and_then(|auth| text(auth, "status"))
    }
}

fn keep_latest_workspaces(mut workspaces: Vec<Value>) -> Value {
    let excess = workspaces.len().saturating_sub(MAX_WORKSPACE_SNAPSHOTS);
    workspaces.drain(..excess);
    Value::Array(workspaces)
}

type Republish = Arc<dyn Fn() -> BoxFuture<'static, ()> + Send + Sync>;

/// What the closures of `makeAntigravityProvider` share.
pub(crate) struct Shared {
    pub(crate) options: AntigravityProviderOptions,
    pub(crate) sign_in_message: String,
    auth_unchecked_message: String,
    pub(crate) metadata: watch::Sender<AntigravityProviderState>,
    /// Disk-discovered skills, kept when callbacks replace workspace commands; the registry will
    /// not rescan them.
    pub(crate) discovered_skills: Mutex<HashMap<String, Value>>,
    pub(crate) thinking_levels: Mutex<AntigravityThinkingLevels>,
    usage_read: Mutex<Option<JoinHandle<()>>>,
    republish: watch::Sender<Option<Republish>>,
    republishing: Mutex<JoinSet<()>>,
}

impl Shared {
    fn new(options: AntigravityProviderOptions) -> Arc<Self> {
        let uses_credentials = options.auth.as_ref().is_some_and(|auth| {
            auth.auth_type == "gemini-api-key" || auth.auth_type == "agent-platform"
        });
        let label = options
            .auth
            .as_ref()
            .map_or_else(String::new, |auth| auth.label.clone());
        let sign_in_message = if uses_credentials {
            format!("Connect with {label} to use Antigravity and load models.")
        } else {
            SIGN_IN_MESSAGE.to_owned()
        };
        let auth_unchecked_message = if uses_credentials {
            format!("Antigravity is installed. Connect with {label} to load models.")
        } else {
            AUTH_UNCHECKED_MESSAGE.to_owned()
        };
        let mut auth = Map::new();
        auth.insert("status".to_owned(), json!("unknown"));
        if let Some(label) = &options.auth {
            auth.insert("type".to_owned(), json!(label.auth_type));
        }
        let mut draft = build_server_provider(BuildServerProviderInput {
            driver: None,
            presentation: ServerProviderPresentation {
                display_name: "Antigravity",
                show_interaction_mode_toggle: Some(false),
                ..ServerProviderPresentation::default()
            },
            enabled: options.enabled,
            checked_at: &(options.now_iso)(),
            models: Vec::new(),
            slash_commands: Vec::new(),
            probe: ProviderProbeResult {
                installed: false,
                version: None,
                status: "warning",
                auth: Value::Object(auth),
                message: Some(
                    if options.enabled {
                        "Checking Antigravity availability."
                    } else {
                        "Antigravity is disabled in Ortres settings."
                    }
                    .to_owned(),
                ),
                usage_limits: None,
            },
        });
        let modes = options
            .remembered_runtime_modes
            .clone()
            .map_or_else(|| json!(RUNTIME_MODES_WITHOUT_AUTO), |modes| json!(modes));
        draft.insert("supportedRuntimeModes".to_owned(), modes);
        draft.insert(
            "setup".to_owned(),
            json!({ "canAuthenticate": true, "canInstall": true }),
        );
        draft.insert("supportsConversationRollback".to_owned(), json!(true));
        draft.insert("supportsTextGeneration".to_owned(), json!(false));
        draft.insert("workspaceSnapshots".to_owned(), json!([]));
        Arc::new(Self {
            options,
            sign_in_message,
            auth_unchecked_message,
            metadata: watch::Sender::new(AntigravityProviderState {
                draft,
                usage_limits: None,
                auth_revision: 0,
            }),
            discovered_skills: Mutex::default(),
            thinking_levels: Mutex::default(),
            usage_read: Mutex::default(),
            republish: watch::Sender::new(None),
            republishing: Mutex::default(),
        })
    }

    pub(crate) fn snapshot(&self) -> ServerProvider {
        let draft = self.metadata.borrow().published();
        (self.options.stamp_identity)(draft)
    }

    fn observe_thinking_levels(&self, config_options: Option<&[Value]>) {
        let model = config_options.and_then(|options| {
            options.iter().find(|option| {
                text(option, "id") == Some("model") || text(option, "category") == Some("model")
            })
        });
        let Some(current) = model
            .filter(|model| text(model, "type") == Some("select"))
            .and_then(|model| text(model, "currentValue"))
            .filter(|current| !current.is_empty())
        else {
            return;
        };
        lock(&self.thinking_levels).insert(
            current.to_owned(),
            antigravity_thinking_config(config_options).cloned(),
        );
    }

    pub(crate) async fn remember_runtime_modes(&self, previous: Option<Value>, next: Vec<String>) {
        if let Some(remember) = &self.options.remember_runtime_modes
            && previous != Some(json!(next))
        {
            remember(next).await;
        }
    }

    /// The quota read can take 30 seconds, so it never blocks readiness or a session start. One
    /// read runs at a time; sign-in and sign-out interrupt it so a stale account never lands.
    fn refresh_usage(self: &Arc<Self>) {
        let Some(probe_usage) = self.options.probe_usage.clone() else {
            return;
        };
        if is_publishing_usage() {
            return;
        }
        let mut read = lock(&self.usage_read);
        if read.as_ref().is_some_and(|read| !read.is_finished()) {
            return;
        }
        let shared = Arc::downgrade(self);
        *read = Some(tokio::spawn(async move {
            let probed = probe_usage().await;
            let Some(shared) = shared.upgrade() else {
                return;
            };
            shared.metadata.send_modify(|state| {
                state.usage_limits =
                    resolve_usage_limits_after_probe(ResolveUsageLimitsAfterProbeInput {
                        published: state.usage_limits.take(),
                        probed: Some(probed),
                    });
            });
            // Enrichment cannot change published limits; a health check publishes them.
            shared.spawn_republish();
        }));
    }

    fn spawn_republish(self: &Arc<Self>) {
        let mut republish = self.republish.subscribe();
        let mut tasks = lock(&self.republishing);
        while tasks.try_join_next().is_some() {}
        tasks.spawn(async move {
            let refresh = republish
                .wait_for(Option::is_some)
                .await
                .ok()
                .and_then(|refresh| refresh.clone());
            if let Some(refresh) = refresh {
                publishing_usage(refresh()).await;
            }
        });
    }

    /// `resetUsage`.
    pub(crate) async fn reset_usage(&self) {
        let read = lock(&self.usage_read).take();
        if let Some(read) = read {
            read.abort();
            // Waits, so an interrupted read cannot write after this returns.
            let _ = read.await;
        }
        if let Some(clear) = &self.options.clear_usage {
            clear().await;
        }
    }

    /// `checkAntigravityProvider`. `deferring` is `DeferringFailedCheck`.
    async fn check_provider(self: &Arc<Self>, deferring: bool) -> ServerProvider {
        if !self.options.enabled {
            return self.snapshot();
        }
        let before = self.metadata.borrow().auth_revision;
        let timeout_ms = resolve_provider_probe_timeout_ms(
            "antigravity",
            HEALTH_CHECK_TIMEOUT_MS,
            &self.options.environment,
        );
        let result = timeout_option(&self.options.sleep, timeout_ms, (self.options.probe)()).await;
        let (initialized, failure) = match result {
            Some(Ok(initialized)) => (Some(initialized), None),
            Some(Err(failure)) => (None, Some(failure)),
            None => (None, None),
        };
        let version = initialized
            .as_ref()
            .and_then(|initialized| initialized.get("agentInfo"))
            .and_then(|info| text(info, "version"));
        let missing = failure.as_ref().is_some_and(is_missing_installation);
        let error_message = match (&initialized, &failure) {
            (Some(_), _) => None,
            (None, Some(AntigravityProbeError::Setup(error))) => {
                let detail = js_trim(&error.detail);
                Some(if detail.is_empty() {
                    "Antigravity could not complete its local health check.".to_owned()
                } else {
                    detail.to_owned()
                })
            }
            (None, Some(_)) if missing => Some(
                "Antigravity ACP runtime is not installed or its executable could not be found."
                    .to_owned(),
            ),
            (None, Some(_)) => {
                Some("Antigravity could not complete its local health check.".to_owned())
            }
            (None, None) => Some(format!(
                "Antigravity did not respond to its local health check within {} seconds.",
                Duration::from_millis(timeout_ms).as_secs_f64()
            )),
        };
        let supports_text_generation = if initialized.is_some() {
            (self.options.supports_text_generation)().await
        } else {
            false
        };
        let updated_at = (self.options.now_iso)();
        let apply_check = |state: &AntigravityProviderState| {
            let mut next = state.clone();
            if state.auth_revision != before {
                return next;
            }
            let authenticated = state.auth_status() == Some("authenticated");
            let unauthenticated = state.auth_status() == Some("unauthenticated");
            let message = error_message.clone().or_else(|| {
                if authenticated {
                    None
                } else if unauthenticated {
                    Some(self.sign_in_message.clone())
                } else {
                    Some(self.auth_unchecked_message.clone())
                }
            });
            let draft = &mut next.draft;
            draft.remove("message");
            draft.insert("installed".to_owned(), json!(!missing));
            // Lightweight custom-launcher probes lack versions; preserve the real handshake's
            // version.
            if let Some(version) =
                version.filter(|version| !version.is_empty() && *version != "unknown")
            {
                draft.insert("version".to_owned(), json!(version));
            }
            let status = if error_message.is_some() {
                "error"
            } else if authenticated {
                "ready"
            } else {
                "warning"
            };
            draft.insert("status".to_owned(), json!(status));
            draft.insert("checkedAt".to_owned(), json!(updated_at));
            if missing {
                next.usage_limits = None;
                for key in ["models", "slashCommands", "skills", "workspaceSnapshots"] {
                    draft.insert(key.to_owned(), json!([]));
                }
                draft.insert("supportsTextGeneration".to_owned(), json!(false));
            }
            if initialized.is_some() {
                draft.insert(
                    "supportsTextGeneration".to_owned(),
                    json!(supports_text_generation && !unauthenticated),
                );
            }
            if let Some(message) = message.filter(|message| !message.is_empty()) {
                draft.insert("message".to_owned(), json!(message));
            }
            next
        };
        // This state is published as it changes, so a failure the managed provider discards
        // stays out.
        let defer_failure = error_message.is_some() && deferring;
        let mut checked = None;
        self.metadata.send_if_modified(|state| {
            let next = apply_check(state);
            checked = Some(next.published());
            let kept =
                defer_failure && state.draft.get("status").and_then(Value::as_str) == Some("ready");
            if kept || next == *state {
                return false;
            }
            *state = next;
            true
        });
        if initialized.is_some() {
            self.refresh_usage();
        }
        match checked {
            Some(draft) => (self.options.stamp_identity)(draft),
            None => self.snapshot(),
        }
    }

    /// `onSessionStarted`; `initialize_result` and `session_setup_result` are the
    /// `AcpSessionRuntimeStartResult` fields.
    async fn on_session_started(
        self: &Arc<Self>,
        initialize_result: &Value,
        session_setup_result: &Value,
        cwd: Option<&str>,
    ) {
        if !self.options.enabled {
            return;
        }
        self.observe_thinking_levels(list(session_setup_result, "configOptions"));
        let (before_revision, before_needs_usage) = {
            let state = self.metadata.borrow();
            (
                state.auth_revision,
                state
                    .usage_limits
                    .as_ref()
                    .is_none_or(|limits| limits.unavailable.is_some()),
            )
        };
        let supports_text_generation = (self.options.supports_text_generation)().await;
        let updated_at = (self.options.now_iso)();
        let modes = antigravity_runtime_modes(session_setup_result);
        let cwd = cwd.filter(|cwd| !cwd.is_empty());
        let models = build_antigravity_models_from_session(
            session_setup_result,
            &lock(&self.thinking_levels),
        );
        let discovered = cwd.and_then(|cwd| lock(&self.discovered_skills).get(cwd).cloned());
        let mut previous_modes = None;
        self.metadata.send_if_modified(|state| {
            if state.auth_revision != before_revision
                && state.auth_status() == Some("unauthenticated")
            {
                previous_modes = Some(json!(modes));
                return false;
            }
            previous_modes = state.draft.get("supportedRuntimeModes").cloned();
            state.auth_revision += 1;
            let draft = &mut state.draft;
            draft.remove("message");
            draft.insert("installed".to_owned(), json!(true));
            draft.insert("status".to_owned(), json!("ready"));
            if let Some(version) = initialize_result
                .get("agentInfo")
                .and_then(|info| text(info, "version"))
                .filter(|version| !version.is_empty())
            {
                draft.insert("version".to_owned(), json!(version));
            }
            let auth = self.options.auth.as_ref();
            draft.insert(
                "auth".to_owned(),
                json!({
                    "status": "authenticated",
                    "type": auth.map_or("oauth-personal", |auth| auth.auth_type.as_str()),
                    "label": auth.map_or("Google account", |auth| auth.label.as_str()),
                }),
            );
            draft.insert("checkedAt".to_owned(), json!(updated_at));
            draft.insert("models".to_owned(), Value::Array(models.clone()));
            draft.insert("supportedRuntimeModes".to_owned(), json!(modes));
            draft.insert(
                "supportsTextGeneration".to_owned(),
                json!(supports_text_generation),
            );
            if let Some(cwd) = cwd {
                let mut workspaces = draft
                    .get("workspaceSnapshots")
                    .and_then(Value::as_array)
                    .cloned()
                    .unwrap_or_default();
                let workspace = workspaces
                    .iter()
                    .find(|entry| text(entry, "cwd") == Some(cwd))
                    .cloned();
                let slash_commands = workspace
                    .as_ref()
                    .and_then(|entry| entry.get("slashCommands"))
                    .or_else(|| draft.get("slashCommands"))
                    .cloned()
                    .unwrap_or_else(|| json!([]));
                let skills = workspace
                    .as_ref()
                    .and_then(|entry| entry.get("skills"))
                    .cloned()
                    .or_else(|| discovered.clone())
                    .unwrap_or_else(|| json!([]));
                workspaces.retain(|entry| text(entry, "cwd") != Some(cwd));
                workspaces.push(json!({
                    "cwd": cwd,
                    "checkedAt": updated_at,
                    "slashCommands": slash_commands,
                    "skills": skills,
                }));
                draft.insert(
                    "workspaceSnapshots".to_owned(),
                    keep_latest_workspaces(workspaces),
                );
            }
            true
        });
        self.remember_runtime_modes(previous_modes, modes).await;
        if before_needs_usage {
            self.refresh_usage();
        }
    }
}

impl Drop for Shared {
    fn drop(&mut self) {
        if let Some(read) = lock(&self.usage_read).take() {
            read.abort();
        }
    }
}

/// `makeAntigravityProvider` up to `onSessionStarted`.
pub struct AntigravityProvider {
    pub(crate) shared: Arc<Shared>,
    pub snapshot: Arc<MadeManagedServerProvider<bool>>,
}

impl AntigravityProvider {
    pub async fn on_session_started(
        &self,
        initialize_result: &Value,
        session_setup_result: &Value,
        cwd: Option<&str>,
    ) {
        self.shared
            .on_session_started(initialize_result, session_setup_result, cwd)
            .await;
    }

    /// `snapshot.getSnapshot`, which reads the published state rather than the last check.
    pub fn get_snapshot(&self) -> ServerProvider {
        self.shared.snapshot()
    }
}

/// Makes the provider and its managed snapshot. `host` is what `makeManagedServerProvider`
/// takes from its context.
pub async fn make_antigravity_provider(
    options: AntigravityProviderOptions,
    host: ManagedProviderHost,
) -> Result<AntigravityProvider, ServerSettingsError> {
    let enabled = options.enabled;
    let shared = Shared::new(options);
    let initial_snapshot = shared.snapshot();
    let check = Arc::downgrade(&shared);
    let fallback = initial_snapshot.clone();
    let enrich = Arc::downgrade(&shared);
    let snapshot = make_managed_server_provider(
        ManagedServerProviderInput {
            // `makeManualOnlyProviderMaintenanceCapabilities`: nothing to look up or run.
            resolve_maintenance: Arc::new(|_| {
                async {
                    ProviderMaintenanceCapabilities {
                        provider: "antigravity".to_owned(),
                        package_name: None,
                        update: None,
                        latest_version: None,
                        lookup_latest_version: None,
                        latest_version_cache_key: None,
                        compare_versions: None,
                        install_path: None,
                        manual_command: None,
                    }
                }
                .boxed()
            }),
            get_settings: Arc::new(move || async move { Ok(enabled) }.boxed()),
            stream_settings: futures::stream::empty().boxed(),
            have_settings_changed: Arc::new(|_: &bool, _: &bool| false),
            initial_snapshot: Box::new(move |_| async move { initial_snapshot }.boxed()),
            check_provider: Arc::new(move |deferring| {
                let shared = check.upgrade();
                let fallback = fallback.clone();
                async move {
                    match shared {
                        Some(shared) => Ok(shared.check_provider(deferring).await),
                        None => Ok(fallback),
                    }
                }
                .boxed()
            }),
            check_usage_limits: None,
            invalidate_usage_cache: None,
            enrich_snapshot: Some(Arc::new(move |input| {
                let shared = enrich.upgrade();
                async move {
                    let Some(shared) = shared else {
                        return;
                    };
                    let mut changes = shared.metadata.subscribe();
                    let stamp = Arc::clone(&shared.options.stamp_identity);
                    drop(shared);
                    loop {
                        let draft = changes.borrow_and_update().published();
                        (input.publish_snapshot)(stamp(draft));
                        if changes.changed().await.is_err() {
                            return;
                        }
                    }
                }
                .boxed()
            })),
            refresh_interval: None,
            refresh_on_interval: RefreshOnInterval::Always,
            check_provider_on_settings_change: None,
        },
        host,
    )
    .await?;
    let snapshot = Arc::new(snapshot);
    let republish = Arc::downgrade(&snapshot);
    shared.republish.send_replace(Some(Arc::new(move || {
        let snapshot = republish.upgrade();
        async move {
            if let Some(snapshot) = snapshot {
                snapshot.refresh().await;
            }
        }
        .boxed()
    })));
    Ok(AntigravityProvider { shared, snapshot })
}

mod on_config_options_updated;
#[cfg(test)]
mod provider_tests;
