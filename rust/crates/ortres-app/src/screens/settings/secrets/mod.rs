#![allow(dead_code)]

//! Settings → Secrets (S21, #4185), following
//! `apps/web/src/components/settings/SecretsSettings.tsx`,
//! `SecretProviderDialog.tsx`, `SecretSourceInput.tsx` and their `.logic.ts` files.
//!
//! Data comes from `fixture.json` in this folder (no real names, paths or secret values; provider
//! entries only hold references). Colours, sizes and fonts come from `crate::theme::Theme` (F2).
//! Controls follow the F3 `crate::ui` contract; they are private here until F3 lands so the screen
//! stays testable, like F8. Every server mutation goes through one `SecretAction` callback (F4).

pub mod strings;

use std::collections::HashSet;
use std::sync::Arc;

use gpui_kit::*;
use serde_json::{Value, json};

use crate::theme::Theme;

pub use strings as copy;

type OnAction = Arc<dyn Fn(SecretAction) + Send + Sync>;

pub const ONE_PASSWORD_KIND: &str = "one_password";
pub const ONE_PASSWORD_LABEL: &str = "1Password";
pub const SECRET_PROVIDER_NAME_MAX_LENGTH: usize = 64;
pub const SECRET_PROVIDER_ACCOUNT_MAX_LENGTH: usize = 253;
pub const SECRET_REFERENCE_MAX_LENGTH: usize = 1024;
pub const PROVIDERS_MANAGE_SCOPE: &str = "providers:manage";
pub const ORCHESTRATION_OPERATE_SCOPE: &str = "orchestration:operate";
pub const CLOUD_SPEECH_PROVIDERS: [&str; 3] = ["openai", "xai", "openrouter"];

#[derive(Clone, Debug, PartialEq)]
pub enum SecretAction {
    UpdateSettings {
        environment_id: String,
        patch: SecretSettingsPatch,
    },
    CheckSecret {
        environment_id: String,
        source: SecretReference,
    },
    RefreshSettings {
        environment_id: String,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct SecretSettingsPatch {
    pub secret_providers: Vec<(String, Option<SecretProviderConfig>)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SecretProviderConfig {
    pub kind: String,
    pub label: String,
    pub config: Value,
}

impl SecretProviderConfig {
    pub fn one_password(label: &str, account: &str) -> Self {
        Self {
            kind: ONE_PASSWORD_KIND.to_owned(),
            label: label.to_owned(),
            config: json!({ "account": account }),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum ClassifiedSecretProvider {
    OnePassword { account: String },
    Unsupported,
}

pub fn classify_secret_provider(provider: &SecretProviderConfig) -> ClassifiedSecretProvider {
    if provider.kind != ONE_PASSWORD_KIND {
        return ClassifiedSecretProvider::Unsupported;
    }
    let Some(account) = provider.config.get("account").and_then(Value::as_str) else {
        return ClassifiedSecretProvider::Unsupported;
    };
    if valid_one_password_account(account) {
        ClassifiedSecretProvider::OnePassword {
            account: account.to_owned(),
        }
    } else {
        ClassifiedSecretProvider::Unsupported
    }
}

fn valid_one_password_account(account: &str) -> bool {
    if account.is_empty() || account.encode_utf16().count() > SECRET_PROVIDER_ACCOUNT_MAX_LENGTH {
        return false;
    }
    let mut characters = account.chars();
    let first = characters.next().unwrap_or_default();
    if !first.is_ascii_alphanumeric() {
        return false;
    }
    characters
        .all(|character| character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-'))
}

#[derive(Clone, Debug, PartialEq)]
pub struct SecretProviderEntry {
    pub id: String,
    pub config: SecretProviderConfig,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SecretProviderUse {
    pub id: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum SecretValue {
    Literal(String),
    Reference(SecretReference),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecretReference {
    pub provider: String,
    pub reference: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProviderEnvironmentVariable {
    pub name: String,
    pub value: SecretValue,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProviderInstanceSettings {
    pub instance_id: String,
    pub driver: String,
    pub display_name: Option<String>,
    pub config: Vec<(String, SecretValue)>,
    pub environment: Vec<ProviderEnvironmentVariable>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SourceControlHostSettings {
    pub kind: String,
    pub tokens: Vec<(String, SecretValue)>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct UsageLimitSourceSettings {
    pub id: String,
    pub label: Option<String>,
    pub url: String,
    pub management_key: SecretValue,
}

#[derive(Clone, Debug, PartialEq)]
pub struct TextGeneratorSettings {
    pub id: String,
    pub label: Option<String>,
    pub base_url: String,
    pub api_key: SecretValue,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DeviceHostSettings {
    pub id: String,
    pub label: String,
    pub token: SecretValue,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct SecretSettingsSnapshot {
    pub provider_instances: Vec<ProviderInstanceSettings>,
    pub source_control_hosts: Vec<SourceControlHostSettings>,
    pub usage_limit_sources: Vec<UsageLimitSourceSettings>,
    pub text_generators: Vec<TextGeneratorSettings>,
    pub eas_device_hosts: Vec<DeviceHostSettings>,
    pub simlock_device_hosts: Vec<DeviceHostSettings>,
    pub cloud_speech_credentials: Vec<(String, SecretValue)>,
}

fn titleize_field_key(key: &str) -> String {
    let mut spaced = String::new();
    for character in key.chars() {
        if character == '-' || character == '_' {
            if !spaced.ends_with(' ') {
                spaced.push(' ');
            }
            continue;
        }
        if character.is_ascii_uppercase()
            && spaced
                .chars()
                .last()
                .is_some_and(|previous| previous.is_ascii_lowercase() || previous.is_ascii_digit())
        {
            spaced.push(' ');
        }
        spaced.push(character);
    }
    let mut characters = spaced.chars();
    match characters.next() {
        Some(first) => first.to_uppercase().chain(characters).collect(),
        None => String::new(),
    }
}

fn provider_client_label(driver: &str) -> Option<&'static str> {
    match driver {
        "antigravity" => Some("Antigravity"),
        "codex" => Some("Codex"),
        _ => None,
    }
}

fn source_control_client_label(kind: &str) -> &str {
    match kind {
        "github" => "GitHub",
        _ => kind,
    }
}

fn cloud_speech_label(provider: &str) -> &str {
    match provider {
        "openai" => "OpenAI",
        "xai" => "Grok Voice Transcribe",
        "openrouter" => "OpenRouter",
        _ => provider,
    }
}

fn reference_of(value: &SecretValue) -> Option<&SecretReference> {
    match value {
        SecretValue::Literal(_) => None,
        SecretValue::Reference(reference) => Some(reference),
    }
}

/// `secretProviderUses` from `SecretsSettings.logic.ts`: what reads from secret provider
/// `provider_id`, one readable name per field, in settings order.
pub fn secret_provider_uses(
    settings: &SecretSettingsSnapshot,
    provider_id: &str,
) -> Vec<SecretProviderUse> {
    let mut uses = Vec::new();
    for instance in &settings.provider_instances {
        let owner = instance
            .display_name
            .clone()
            .or_else(|| provider_client_label(&instance.driver).map(str::to_owned))
            .unwrap_or_else(|| instance.instance_id.clone());
        for (field, value) in &instance.config {
            if reference_of(value).is_some_and(|reference| reference.provider == provider_id) {
                uses.push(SecretProviderUse {
                    id: format!("provider:{}:{field}:", instance.instance_id),
                    label: format!("{owner} · {}", titleize_field_key(field)),
                });
            }
        }
        for variable in &instance.environment {
            if reference_of(&variable.value)
                .is_some_and(|reference| reference.provider == provider_id)
            {
                uses.push(SecretProviderUse {
                    id: format!("provider:{}:env:{}", instance.instance_id, variable.name),
                    label: format!("{owner} · {}", variable.name),
                });
            }
        }
    }
    for host in &settings.source_control_hosts {
        let owner = source_control_client_label(&host.kind);
        for (key, value) in &host.tokens {
            if reference_of(value).is_some_and(|reference| reference.provider == provider_id) {
                uses.push(SecretProviderUse {
                    id: format!("source-control:{}:tokens:{key}", host.kind),
                    label: format!("{owner} · {key}"),
                });
            }
        }
    }
    for source in &settings.usage_limit_sources {
        if reference_of(&source.management_key)
            .is_some_and(|reference| reference.provider == provider_id)
        {
            let owner = source.label.clone().unwrap_or_else(|| source.url.clone());
            uses.push(SecretProviderUse {
                id: format!("usage-limit:{}:managementKey:", source.id),
                label: format!("{owner} · {}", titleize_field_key("managementKey")),
            });
        }
    }
    for generator in &settings.text_generators {
        if reference_of(&generator.api_key)
            .is_some_and(|reference| reference.provider == provider_id)
        {
            let owner = generator
                .label
                .clone()
                .unwrap_or_else(|| generator.base_url.clone());
            uses.push(SecretProviderUse {
                id: format!("text-generator:{}:apiKey:", generator.id),
                label: format!("{owner} · {}", titleize_field_key("apiKey")),
            });
        }
    }
    for host in &settings.eas_device_hosts {
        if reference_of(&host.token).is_some_and(|reference| reference.provider == provider_id) {
            uses.push(SecretProviderUse {
                id: format!("eas:{}:accessToken:", host.id),
                label: format!("{} · {}", host.label, titleize_field_key("accessToken")),
            });
        }
    }
    for host in &settings.simlock_device_hosts {
        if reference_of(&host.token).is_some_and(|reference| reference.provider == provider_id) {
            uses.push(SecretProviderUse {
                id: format!("simlock:{}:agentToken:", host.id),
                label: format!("{} · {}", host.label, titleize_field_key("agentToken")),
            });
        }
    }
    for provider in CLOUD_SPEECH_PROVIDERS {
        let matching = settings
            .cloud_speech_credentials
            .iter()
            .find(|(id, _)| id == provider)
            .map(|(_, value)| value);
        if matching
            .and_then(reference_of)
            .is_some_and(|reference| reference.provider == provider_id)
        {
            uses.push(SecretProviderUse {
                id: format!("voice:{provider}"),
                label: copy::VOICE_USE.replace("{provider}", cloud_speech_label(provider)),
            });
        }
    }
    uses
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecretProviderDraft {
    pub name: String,
    pub account: String,
}

impl SecretProviderDraft {
    pub fn empty() -> Self {
        Self {
            name: String::new(),
            account: String::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SecretProviderTarget {
    Add,
    Edit(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SecretProviderDraftIssues {
    pub name: Option<String>,
    pub account: Option<String>,
}

fn secret_provider_id_from_name(name: &str) -> Option<String> {
    let mut slug = String::new();
    let mut separator = false;
    for character in name.to_lowercase().chars() {
        if character.is_ascii_alphanumeric() {
            if separator && !slug.is_empty() {
                slug.push('-');
            }
            separator = false;
            slug.push(character);
        } else {
            separator = true;
        }
    }
    slug.truncate(SECRET_PROVIDER_NAME_MAX_LENGTH);
    while slug.ends_with('-') {
        slug.pop();
    }
    if slug.is_empty() || slug.encode_utf16().count() > SECRET_PROVIDER_NAME_MAX_LENGTH {
        return None;
    }
    let mut characters = slug.chars();
    let first = characters.next()?;
    if !first.is_ascii_alphanumeric() {
        return None;
    }
    if characters
        .all(|character| character.is_ascii_alphanumeric() || character == '_' || character == '-')
    {
        Some(slug)
    } else {
        None
    }
}

pub fn draft_from_secret_provider(provider: &SecretProviderConfig) -> SecretProviderDraft {
    let account = match classify_secret_provider(provider) {
        ClassifiedSecretProvider::OnePassword { account } => account,
        ClassifiedSecretProvider::Unsupported => String::new(),
    };
    SecretProviderDraft {
        name: provider.label.clone(),
        account,
    }
}

/// `secretProviderFromDraft` from `SecretProviderDialog.logic.ts`: the settings entry a draft adds
/// or replaces, or every field that blocks it, one message each.
pub fn secret_provider_from_draft(
    draft: &SecretProviderDraft,
    existing_ids: &HashSet<String>,
    target: &SecretProviderTarget,
) -> Result<(String, SecretProviderConfig), SecretProviderDraftIssues> {
    let label = draft.name.trim();
    let account = draft.account.trim();
    let mut name_issue: Option<String> = None;
    let mut id: Option<String> = None;
    if label.is_empty() {
        name_issue = Some(copy::NAME_REQUIRED.to_owned());
    } else {
        id = match target {
            SecretProviderTarget::Edit(existing) => Some(existing.clone()),
            SecretProviderTarget::Add => secret_provider_id_from_name(label),
        };
        if id.is_none() {
            name_issue = Some(copy::NAME_NEEDS_ALNUM.to_owned());
        } else if matches!(target, SecretProviderTarget::Add)
            && id
                .as_ref()
                .is_some_and(|candidate| existing_ids.contains(candidate))
        {
            name_issue = Some(copy::NAME_EXISTS.to_owned());
        }
    }
    let account_issue = if account.is_empty() {
        Some(copy::ACCOUNT_REQUIRED.to_owned())
    } else if !valid_one_password_account(account) {
        Some(copy::ACCOUNT_INVALID.to_owned())
    } else {
        None
    };
    if name_issue.is_some() || account_issue.is_some() || id.is_none() {
        return Err(SecretProviderDraftIssues {
            name: name_issue,
            account: account_issue,
        });
    }
    Ok((
        id.unwrap_or_default(),
        SecretProviderConfig::one_password(label, account),
    ))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConnectionPhase {
    Connected,
    Disconnected,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OperateAccess {
    Granted,
    Denied,
    Pending,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProviderEnvironmentAccess {
    Editable,
    LoadingConfig,
    LoadingPermissions,
    ReadOnly,
    Unavailable,
    Error,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionGrant {
    pub authenticated: bool,
    pub scopes: Vec<String>,
    pub permissions: Option<Vec<String>>,
    pub server_update_scope: Option<String>,
}

pub fn session_grants_scope(session: &SessionGrant, scope: &str) -> bool {
    if !session.authenticated {
        return false;
    }
    if let Some(permissions) = &session.permissions {
        return permissions.iter().any(|granted| granted == scope);
    }
    if session.scopes.iter().any(|granted| granted == scope) {
        return true;
    }
    if session.server_update_scope.is_some() {
        return false;
    }
    let parent = match scope {
        PROVIDERS_MANAGE_SCOPE => Some(ORCHESTRATION_OPERATE_SCOPE),
        _ => None,
    };
    parent.is_some_and(|parent| session.scopes.iter().any(|granted| granted == parent))
}

pub fn resolve_remote_operate_access(
    session: Option<&SessionGrant>,
    is_pending: bool,
    has_error: bool,
) -> OperateAccess {
    if has_error {
        return OperateAccess::Denied;
    }
    let Some(session) = session else {
        return if is_pending {
            OperateAccess::Pending
        } else {
            OperateAccess::Denied
        };
    };
    if session_grants_scope(session, PROVIDERS_MANAGE_SCOPE) {
        OperateAccess::Granted
    } else {
        OperateAccess::Denied
    }
}

pub fn classify_provider_environment_access(
    connection_phase: &ConnectionPhase,
    has_server_config: bool,
    operate_access: &OperateAccess,
) -> ProviderEnvironmentAccess {
    if *connection_phase == ConnectionPhase::Error {
        return ProviderEnvironmentAccess::Error;
    }
    if *connection_phase != ConnectionPhase::Connected {
        return ProviderEnvironmentAccess::Unavailable;
    }
    if !has_server_config {
        return ProviderEnvironmentAccess::LoadingConfig;
    }
    if *operate_access == OperateAccess::Pending {
        return ProviderEnvironmentAccess::LoadingPermissions;
    }
    if *operate_access == OperateAccess::Denied {
        return ProviderEnvironmentAccess::ReadOnly;
    }
    ProviderEnvironmentAccess::Editable
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SecretSettingsLoad {
    Loading,
    Failed(String),
    Loaded,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SecretsEnvironment {
    pub environment_id: String,
    pub label: String,
    pub phase: ConnectionPhase,
    pub has_server_config: bool,
    pub supports_secret_provider_settings: bool,
    pub project_scoped: bool,
    pub session: Option<SessionGrant>,
    pub session_pending: bool,
    pub session_error: bool,
    pub load: SecretSettingsLoad,
    pub providers: Vec<SecretProviderEntry>,
    pub settings: SecretSettingsSnapshot,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SecretsScreenState {
    Disconnected,
    NeedsUpdate,
    Loading,
    Failed(String),
    Loaded {
        access: ProviderEnvironmentAccess,
        read_only: bool,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecretDialog {
    pub environment_id: String,
    pub environment_label: String,
    pub target: SecretProviderTarget,
    pub existing_label: Option<String>,
    pub existing_ids: HashSet<String>,
    pub draft: SecretProviderDraft,
    pub submitted: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RemoveTarget {
    pub provider_id: String,
    pub label: String,
    pub uses: Vec<SecretProviderUse>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SecretsModel {
    pub environment: Option<SecretsEnvironment>,
    pub dialog: Option<SecretDialog>,
    pub remove_target: Option<RemoveTarget>,
    pub busy: Option<String>,
    pub toast_error: Option<String>,
    pub revealed_accounts: HashSet<String>,
}

pub fn redacted_placeholder(value: &str) -> String {
    const ALPHABET: &[u8] = b"abcdefghjkmnpqrstuvwxyz23456789";
    let mut state: u32 = 0x811c9dc5;
    for unit in value.encode_utf16() {
        state ^= u32::from(unit);
        state = state.wrapping_mul(0x01000193);
    }
    let mut next_char = || {
        state = (state ^ (state >> 13)).wrapping_mul(0x85ebca6b);
        state = (state ^ (state >> 16)).wrapping_mul(0xc2b2ae35);
        let index = (i64::from(state as i32).unsigned_abs() as usize) % ALPHABET.len();
        char::from(ALPHABET[index])
    };
    value
        .chars()
        .map(|character| match character {
            '@' | '.' | '-' | '_' => character,
            _ => next_char(),
        })
        .collect()
}

impl SecretsModel {
    pub fn recorded() -> Self {
        Self::from_fixture(
            &serde_json::from_str(include_str!("fixture.json")).unwrap_or_else(|_| json!({})),
        )
    }

    pub fn from_fixture(value: &Value) -> Self {
        let environment = value
            .get("environment")
            .and_then(Value::as_object)
            .map(|environment| parse_environment(environment, value));
        Self {
            environment,
            dialog: None,
            remove_target: None,
            busy: None,
            toast_error: None,
            revealed_accounts: HashSet::new(),
        }
    }

    pub fn environment(&self) -> Option<&SecretsEnvironment> {
        self.environment.as_ref()
    }

    pub fn providers(&self) -> &[SecretProviderEntry] {
        self.environment
            .as_ref()
            .map(|environment| environment.providers.as_slice())
            .unwrap_or(&[])
    }

    pub fn state(&self) -> SecretsScreenState {
        let Some(environment) = &self.environment else {
            return SecretsScreenState::Disconnected;
        };
        if environment.phase != ConnectionPhase::Connected {
            return SecretsScreenState::Disconnected;
        }
        if environment.has_server_config && !environment.supports_secret_provider_settings {
            return SecretsScreenState::NeedsUpdate;
        }
        let operate_access = resolve_remote_operate_access(
            environment.session.as_ref(),
            environment.session_pending,
            environment.session_error,
        );
        let access = classify_provider_environment_access(
            &environment.phase,
            environment.has_server_config,
            &operate_access,
        );
        if matches!(
            &access,
            ProviderEnvironmentAccess::LoadingConfig
                | ProviderEnvironmentAccess::LoadingPermissions
        ) {
            return SecretsScreenState::Loading;
        }
        match &environment.load {
            SecretSettingsLoad::Loading => SecretsScreenState::Loading,
            SecretSettingsLoad::Failed(message) => SecretsScreenState::Failed(message.clone()),
            SecretSettingsLoad::Loaded => SecretsScreenState::Loaded {
                read_only: access != ProviderEnvironmentAccess::Editable
                    || environment.project_scoped,
                access,
            },
        }
    }

    pub fn can_edit(&self) -> bool {
        matches!(
            self.state(),
            SecretsScreenState::Loaded {
                read_only: false,
                ..
            }
        )
    }

    pub fn uses_for(&self, provider_id: &str) -> Vec<SecretProviderUse> {
        self.environment
            .as_ref()
            .map(|environment| secret_provider_uses(&environment.settings, provider_id))
            .unwrap_or_default()
    }

    pub fn provider(&self, id: &str) -> Option<&SecretProviderEntry> {
        self.environment
            .as_ref()?
            .providers
            .iter()
            .find(|entry| entry.id == id)
    }

    pub fn toggle_account_reveal(&mut self, id: &str) {
        if !self.revealed_accounts.remove(id) {
            self.revealed_accounts.insert(id.to_owned());
        }
    }

    pub fn is_account_revealed(&self, id: &str) -> bool {
        self.revealed_accounts.contains(id)
    }

    pub fn account_display(&self, entry: &SecretProviderEntry) -> Option<String> {
        let ClassifiedSecretProvider::OnePassword { account } =
            classify_secret_provider(&entry.config)
        else {
            return None;
        };
        if self.is_account_revealed(&entry.id) {
            Some(account)
        } else {
            Some(redacted_placeholder(&account))
        }
    }

    pub fn open_add(&mut self) {
        if !self.can_edit() {
            return;
        }
        let Some(environment) = &self.environment else {
            return;
        };
        let existing_ids = environment
            .providers
            .iter()
            .map(|entry| entry.id.clone())
            .collect();
        self.dialog = Some(SecretDialog {
            environment_id: environment.environment_id.clone(),
            environment_label: environment.label.clone(),
            target: SecretProviderTarget::Add,
            existing_label: None,
            existing_ids,
            draft: SecretProviderDraft::empty(),
            submitted: false,
        });
        self.remove_target = None;
    }

    pub fn open_edit(&mut self, id: &str) {
        if !self.can_edit() {
            return;
        }
        let Some(environment) = &self.environment else {
            return;
        };
        let Some(entry) = environment.providers.iter().find(|entry| entry.id == id) else {
            return;
        };
        if !matches!(
            classify_secret_provider(&entry.config),
            ClassifiedSecretProvider::OnePassword { .. }
        ) {
            return;
        }
        let existing_ids = environment
            .providers
            .iter()
            .map(|entry| entry.id.clone())
            .collect();
        let draft = draft_from_secret_provider(&entry.config);
        self.dialog = Some(SecretDialog {
            environment_id: environment.environment_id.clone(),
            environment_label: environment.label.clone(),
            target: SecretProviderTarget::Edit(id.to_owned()),
            existing_label: Some(entry.config.label.clone()),
            existing_ids,
            draft,
            submitted: false,
        });
        self.remove_target = None;
    }

    pub fn close_dialog(&mut self) {
        self.dialog = None;
    }

    pub fn patch_draft(&mut self, change: impl FnOnce(&mut SecretProviderDraft)) {
        if let Some(dialog) = &mut self.dialog {
            change(&mut dialog.draft);
            dialog.draft.name = truncate_utf16(&dialog.draft.name, SECRET_PROVIDER_NAME_MAX_LENGTH);
            dialog.draft.account =
                truncate_utf16(&dialog.draft.account, SECRET_PROVIDER_ACCOUNT_MAX_LENGTH);
        }
    }

    pub fn visible_dialog_issues(&self) -> SecretProviderDraftIssues {
        let Some(dialog) = &self.dialog else {
            return SecretProviderDraftIssues::default();
        };
        if !dialog.submitted {
            return SecretProviderDraftIssues::default();
        }
        secret_provider_from_draft(&dialog.draft, &dialog.existing_ids, &dialog.target)
            .err()
            .unwrap_or_default()
    }

    pub fn save_dialog(&mut self, on_action: &OnAction) {
        let Some(dialog) = &mut self.dialog else {
            return;
        };
        dialog.submitted = true;
        let result =
            secret_provider_from_draft(&dialog.draft, &dialog.existing_ids, &dialog.target);
        let Ok((id, config)) = result else {
            return;
        };
        let environment_id = dialog.environment_id.clone();
        on_action(SecretAction::UpdateSettings {
            environment_id,
            patch: SecretSettingsPatch {
                secret_providers: vec![(id, Some(config))],
            },
        });
        self.dialog = None;
    }

    pub fn request_remove(&mut self, id: &str) {
        if !self.can_edit() {
            return;
        }
        let Some(environment) = &self.environment else {
            return;
        };
        let Some(entry) = environment.providers.iter().find(|entry| entry.id == id) else {
            return;
        };
        self.remove_target = Some(RemoveTarget {
            provider_id: id.to_owned(),
            label: entry.config.label.clone(),
            uses: secret_provider_uses(&environment.settings, id),
        });
        self.dialog = None;
    }

    pub fn cancel_remove(&mut self) {
        self.remove_target = None;
    }

    pub fn confirm_remove(&mut self, on_action: &OnAction) {
        let Some(target) = self.remove_target.take() else {
            return;
        };
        let Some(environment) = &self.environment else {
            return;
        };
        self.busy = Some(target.provider_id.clone());
        on_action(SecretAction::UpdateSettings {
            environment_id: environment.environment_id.clone(),
            patch: SecretSettingsPatch {
                secret_providers: vec![(target.provider_id, None)],
            },
        });
    }

    pub fn refresh(&self, on_action: &OnAction) {
        let Some(environment) = &self.environment else {
            return;
        };
        on_action(SecretAction::RefreshSettings {
            environment_id: environment.environment_id.clone(),
        });
    }

    pub fn set_error(&mut self, message: String) {
        self.toast_error = Some(message);
    }
}

fn truncate_utf16(text: &str, max_units: usize) -> String {
    let mut units = 0;
    let mut out = String::new();
    for character in text.chars() {
        let size = character.len_utf16();
        if units + size > max_units {
            break;
        }
        units += size;
        out.push(character);
    }
    out
}

fn parse_connection_phase(value: Option<&Value>) -> ConnectionPhase {
    match value.and_then(Value::as_str) {
        Some("connected") => ConnectionPhase::Connected,
        Some("error") => ConnectionPhase::Error,
        _ => ConnectionPhase::Disconnected,
    }
}

fn parse_session(value: Option<&Value>) -> Option<SessionGrant> {
    let session = value?.as_object()?;
    Some(SessionGrant {
        authenticated: session
            .get("authenticated")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        scopes: session
            .get("scopes")
            .and_then(Value::as_array)
            .map(|scopes| {
                scopes
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
        permissions: session
            .get("permissions")
            .and_then(Value::as_array)
            .map(|permissions| {
                permissions
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            }),
        server_update_scope: session
            .get("auth")
            .and_then(|auth| auth.get("serverUpdateScope"))
            .and_then(Value::as_str)
            .map(str::to_owned),
    })
}

fn parse_environment(
    environment: &serde_json::Map<String, Value>,
    root: &Value,
) -> SecretsEnvironment {
    let load = match environment.get("state").and_then(Value::as_str) {
        Some("loading") => SecretSettingsLoad::Loading,
        Some("failed") => SecretSettingsLoad::Failed(
            environment
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
        ),
        _ => SecretSettingsLoad::Loaded,
    };
    let providers = root
        .get("providers")
        .and_then(Value::as_array)
        .map(|providers| providers.iter().filter_map(parse_provider_entry).collect())
        .unwrap_or_default();
    let settings = root
        .get("settings")
        .map(parse_settings_snapshot)
        .unwrap_or_default();
    SecretsEnvironment {
        environment_id: environment
            .get("environmentId")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        label: environment
            .get("label")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned(),
        phase: parse_connection_phase(environment.get("phase")),
        has_server_config: environment
            .get("hasServerConfig")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        supports_secret_provider_settings: environment
            .get("secretProviderSettings")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        project_scoped: environment
            .get("projectScoped")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        session: parse_session(environment.get("session")),
        session_pending: environment
            .get("sessionPending")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        session_error: environment
            .get("sessionError")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        load,
        providers,
        settings,
    }
}

fn parse_provider_entry(value: &Value) -> Option<SecretProviderEntry> {
    let entry = value.as_object()?;
    let id = entry.get("id").and_then(Value::as_str)?.to_owned();
    let kind = entry
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let label = entry
        .get("label")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_owned();
    let config = entry.get("config").cloned().unwrap_or(Value::Null);
    Some(SecretProviderEntry {
        id,
        config: SecretProviderConfig {
            kind,
            label,
            config,
        },
    })
}

fn parse_secret_value(value: Option<&Value>) -> SecretValue {
    let Some(value) = value else {
        return SecretValue::Literal(String::new());
    };
    if let Some(text) = value.as_str() {
        return SecretValue::Literal(text.to_owned());
    }
    let Some(object) = value.as_object() else {
        return SecretValue::Literal(String::new());
    };
    let (Some(provider), Some(reference)) = (
        object.get("provider").and_then(Value::as_str),
        object.get("reference").and_then(Value::as_str),
    ) else {
        return SecretValue::Literal(String::new());
    };
    match decode_secret_reference(provider, reference) {
        Some(reference) => SecretValue::Reference(reference),
        None => SecretValue::Literal(String::new()),
    }
}

fn parse_secret_fields(value: Option<&Value>) -> Vec<(String, SecretValue)> {
    value
        .and_then(Value::as_object)
        .map(|fields| {
            fields
                .iter()
                .map(|(field, value)| (field.clone(), parse_secret_value(Some(value))))
                .collect()
        })
        .unwrap_or_default()
}

fn parse_settings_snapshot(value: &Value) -> SecretSettingsSnapshot {
    let provider_instances = value
        .get("providerInstances")
        .and_then(Value::as_array)
        .map(|instances| {
            instances
                .iter()
                .filter_map(|instance| {
                    let instance = instance.as_object()?;
                    let environment = instance
                        .get("environment")
                        .and_then(Value::as_array)
                        .map(|variables| {
                            variables
                                .iter()
                                .filter_map(|variable| {
                                    let name =
                                        variable.get("name").and_then(Value::as_str)?.to_owned();
                                    let value = parse_secret_value(
                                        variable.get("reference").or_else(|| variable.get("value")),
                                    );
                                    Some(ProviderEnvironmentVariable { name, value })
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    Some(ProviderInstanceSettings {
                        instance_id: instance
                            .get("instanceId")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        driver: instance
                            .get("driver")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        display_name: instance
                            .get("displayName")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        config: parse_secret_fields(instance.get("config")),
                        environment,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let source_control_hosts = value
        .get("sourceControlHosts")
        .and_then(Value::as_array)
        .map(|hosts| {
            hosts
                .iter()
                .filter_map(|host| {
                    let kind = host.get("kind").and_then(Value::as_str)?.to_owned();
                    let tokens = host
                        .get("tokens")
                        .and_then(Value::as_object)
                        .map(|tokens| {
                            tokens
                                .iter()
                                .map(|(key, value)| (key.clone(), parse_secret_value(Some(value))))
                                .collect()
                        })
                        .unwrap_or_default();
                    Some(SourceControlHostSettings { kind, tokens })
                })
                .collect()
        })
        .unwrap_or_default();
    let usage_limit_sources = value
        .get("usageLimitSources")
        .and_then(Value::as_array)
        .map(|sources| {
            sources
                .iter()
                .filter_map(|source| {
                    Some(UsageLimitSourceSettings {
                        id: source.get("id").and_then(Value::as_str)?.to_owned(),
                        label: source
                            .get("label")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        url: source
                            .get("url")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        management_key: parse_secret_value(source.get("managementKey")),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let text_generators = value
        .get("textGenerators")
        .and_then(Value::as_array)
        .map(|generators| {
            generators
                .iter()
                .filter_map(|generator| {
                    Some(TextGeneratorSettings {
                        id: generator.get("id").and_then(Value::as_str)?.to_owned(),
                        label: generator
                            .get("label")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                        base_url: generator
                            .get("baseUrl")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        api_key: parse_secret_value(generator.get("apiKey")),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let parse_hosts = |key: &str, token_key: &str| -> Vec<DeviceHostSettings> {
        value
            .get(key)
            .and_then(Value::as_array)
            .map(|hosts| {
                hosts
                    .iter()
                    .filter_map(|host| {
                        Some(DeviceHostSettings {
                            id: host.get("id").and_then(Value::as_str)?.to_owned(),
                            label: host
                                .get("label")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned(),
                            token: parse_secret_value(host.get(token_key)),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default()
    };
    let cloud_speech_credentials = value
        .get("cloudSpeechCredentials")
        .and_then(Value::as_array)
        .map(|credentials| {
            credentials
                .iter()
                .filter_map(|credential| {
                    let provider = credential.get("provider").and_then(Value::as_str)?;
                    Some((
                        provider.to_owned(),
                        parse_secret_value(credential.get("credential")),
                    ))
                })
                .collect()
        })
        .unwrap_or_default();
    SecretSettingsSnapshot {
        provider_instances,
        source_control_hosts,
        usage_limit_sources,
        text_generators,
        eas_device_hosts: parse_hosts("easDeviceHosts", "accessToken"),
        simlock_device_hosts: parse_hosts("simlockDeviceHosts", "agentToken"),
        cloud_speech_credentials,
    }
}

pub fn is_secret_provider_slug(value: &str) -> bool {
    if value.is_empty() || value.encode_utf16().count() > 64 {
        return false;
    }
    let mut characters = value.chars();
    let Some(first) = characters.next() else {
        return false;
    };
    first.is_ascii_alphanumeric()
        && characters.all(|character| {
            character.is_ascii_alphanumeric() || character == '_' || character == '-'
        })
}

pub fn decode_secret_reference(provider: &str, reference: &str) -> Option<SecretReference> {
    if !is_secret_provider_slug(provider) {
        return None;
    }
    let trimmed = reference.trim();
    if trimmed.is_empty()
        || trimmed.encode_utf16().count() > SECRET_REFERENCE_MAX_LENGTH
        || trimmed.contains('\n')
        || trimmed.contains('\r')
    {
        return None;
    }
    Some(SecretReference {
        provider: provider.to_owned(),
        reference: trimmed.to_owned(),
    })
}

fn valid_one_password_name_segment(segment: &str) -> bool {
    let mut characters = segment.chars();
    let Some(first) = characters.next() else {
        return false;
    };
    if !(first.is_ascii_alphanumeric() || matches!(first, '.' | '_' | '-')) {
        return false;
    }
    let mut last = first;
    for character in characters {
        if !(character.is_ascii_alphanumeric() || matches!(character, '.' | '_' | '-' | ' ')) {
            return false;
        }
        last = character;
    }
    last.is_ascii_alphanumeric() || matches!(last, '.' | '_' | '-')
}

pub fn is_one_password_reference(reference: &str) -> bool {
    if reference.encode_utf16().count() > SECRET_REFERENCE_MAX_LENGTH {
        return false;
    }
    let Some(rest) = reference.strip_prefix("op://") else {
        return false;
    };
    let (path, query) = match rest.split_once('?') {
        Some((path, query)) => (path, Some(query)),
        None => (rest, None),
    };
    if let Some(query) = query {
        let Some((key, value)) = query.split_once('=') else {
            return false;
        };
        if key.is_empty()
            || value.is_empty()
            || !key
                .chars()
                .all(|character| character.is_ascii_lowercase() || character == '-')
            || !value.chars().all(|character| {
                character.is_ascii_alphanumeric() || matches!(character, '_' | '-')
            })
        {
            return false;
        }
    }
    let segments: Vec<&str> = path.split('/').collect();
    (3..=4).contains(&segments.len())
        && segments
            .iter()
            .all(|segment| valid_one_password_name_segment(segment))
}

fn definition_is_reference(provider_source: Option<&SecretSource>, reference: &str) -> bool {
    match provider_source.map(|source| source.kind.as_str()) {
        Some(ONE_PASSWORD_KIND) => is_one_password_reference(reference),
        _ => true,
    }
}

fn definition_reference_placeholder(
    provider_source: Option<&SecretSource>,
) -> Option<&'static str> {
    match provider_source.map(|source| source.kind.as_str()) {
        Some(ONE_PASSWORD_KIND) => Some(copy::ONE_PASSWORD_REFERENCE_PLACEHOLDER),
        _ => None,
    }
}

fn definition_invalid_reference_message(provider_source: Option<&SecretSource>) -> &'static str {
    match provider_source.map(|source| source.kind.as_str()) {
        Some(ONE_PASSWORD_KIND) => copy::ONE_PASSWORD_REFERENCE_HINT,
        _ => copy::INVALID_SECRET_REFERENCE,
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecretSource {
    pub id: String,
    pub kind: String,
    pub label: String,
}

/// `useSecretSources` from `SecretSourceInput.tsx`: secret providers a setting can point at; empty
/// when the environment cannot read references.
pub fn secret_sources(
    secret_providers_flag: bool,
    secret_references: bool,
    providers: &[SecretProviderEntry],
) -> Vec<SecretSource> {
    if !(secret_providers_flag && secret_references) {
        return Vec::new();
    }
    providers
        .iter()
        .filter(|entry| {
            !matches!(
                classify_secret_provider(&entry.config),
                ClassifiedSecretProvider::Unsupported
            )
        })
        .map(|entry| SecretSource {
            id: entry.id.clone(),
            kind: entry.config.kind.clone(),
            label: entry.config.label.clone(),
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SecretValueChange {
    None,
    Clear,
    Set(SecretReference),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecretSourceOutcome {
    pub change: SecretValueChange,
    pub validity: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SecretCheck {
    Checking,
    Resolved,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SecretCheckState {
    pub secret_key: String,
    pub state: SecretCheck,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SecretSourceState {
    pub label: String,
    pub sources: Vec<SecretSource>,
    pub secret: Option<SecretReference>,
    pub pending_provider: Option<String>,
    pub rejected_reference: Option<String>,
    pub can_check_capability: bool,
    pub can_check_permission: bool,
    pub check: Option<SecretCheckState>,
    generation: u64,
}

fn secret_key(provider: &str, reference: &str) -> String {
    format!("{provider}\u{0}{reference}")
}

impl SecretSourceState {
    pub fn new(
        label: Option<&str>,
        sources: Vec<SecretSource>,
        secret: Option<SecretReference>,
        can_check_capability: bool,
        can_check_permission: bool,
    ) -> Self {
        Self {
            label: label
                .map(str::to_owned)
                .unwrap_or_else(|| copy::SECRET.to_owned()),
            sources,
            secret,
            pending_provider: None,
            rejected_reference: None,
            can_check_capability,
            can_check_permission,
            check: None,
            generation: 0,
        }
    }

    pub fn provider(&self) -> Option<String> {
        self.pending_provider
            .clone()
            .or_else(|| self.secret.as_ref().map(|secret| secret.provider.clone()))
    }

    pub fn source_visible(&self) -> bool {
        !self.sources.is_empty() || self.provider().is_some()
    }

    pub fn provider_source(&self) -> Option<&SecretSource> {
        let provider = self.provider()?;
        self.sources.iter().find(|source| source.id == provider)
    }

    pub fn source_aria_label(&self) -> String {
        copy::SOURCE_ARIA.replace("{label}", &self.label)
    }

    pub fn source_title(&self) -> String {
        let Some(provider) = self.provider() else {
            return copy::VALUE_SOURCE.to_owned();
        };
        self.sources
            .iter()
            .find(|source| source.id == provider)
            .map(|source| source.label.clone())
            .unwrap_or(provider)
    }

    pub fn reference_value(&self) -> String {
        if let Some(rejected) = &self.rejected_reference {
            return rejected.clone();
        }
        let Some(provider) = self.provider() else {
            return String::new();
        };
        self.secret
            .as_ref()
            .filter(|secret| secret.provider == provider)
            .map(|secret| secret.reference.clone())
            .unwrap_or_default()
    }

    pub fn reference_placeholder(&self) -> Option<&'static str> {
        definition_reference_placeholder(self.provider_source())
    }

    pub fn invalid_reference_message(&self) -> &'static str {
        definition_invalid_reference_message(self.provider_source())
    }

    pub fn reference_aria_label(&self) -> String {
        copy::REFERENCE_ARIA.replace("{label}", &self.label)
    }

    pub fn select_source(&mut self, next: Option<&str>) -> SecretSourceOutcome {
        self.rejected_reference = None;
        let Some(next) = next else {
            self.pending_provider = None;
            let change = if self.secret.take().is_some() {
                SecretValueChange::Clear
            } else {
                SecretValueChange::None
            };
            return SecretSourceOutcome {
                change,
                validity: true,
            };
        };
        let same = self
            .secret
            .as_ref()
            .is_some_and(|secret| secret.provider == next);
        self.pending_provider = if same { None } else { Some(next.to_owned()) };
        SecretSourceOutcome {
            change: SecretValueChange::None,
            validity: same,
        }
    }

    pub fn commit_reference(&mut self, next: &str) -> SecretSourceOutcome {
        let Some(provider) = self.provider() else {
            return SecretSourceOutcome {
                change: SecretValueChange::None,
                validity: false,
            };
        };
        if next.trim().is_empty() {
            self.rejected_reference = None;
            let clears = self.pending_provider.is_none() && self.secret.is_some();
            let change = if clears {
                self.secret = None;
                SecretValueChange::Clear
            } else {
                SecretValueChange::None
            };
            return SecretSourceOutcome {
                change,
                validity: clears,
            };
        }
        let decoded = decode_secret_reference(&provider, next);
        let accepted = decoded.as_ref().is_some_and(|decoded| {
            definition_is_reference(self.provider_source(), &decoded.reference)
        });
        let Some(decoded) = decoded.filter(|_| accepted) else {
            self.rejected_reference = Some(next.to_owned());
            return SecretSourceOutcome {
                change: SecretValueChange::None,
                validity: false,
            };
        };
        self.rejected_reference = None;
        self.pending_provider = None;
        self.secret = Some(decoded.clone());
        SecretSourceOutcome {
            change: SecretValueChange::Set(decoded),
            validity: true,
        }
    }

    pub fn check_button_visible(&self, environment_present: bool) -> bool {
        environment_present
            && self.secret.is_some()
            && self.pending_provider.is_none()
            && self.rejected_reference.is_none()
    }

    pub fn check_button_label(&self) -> String {
        copy::CHECK_LABEL.replace("{label}", &self.label)
    }

    fn current_secret_key(&self) -> Option<String> {
        self.secret
            .as_ref()
            .map(|secret| secret_key(&secret.provider, &secret.reference))
    }

    fn current_check(&self) -> Option<&SecretCheck> {
        let key = self.current_secret_key()?;
        self.check
            .as_ref()
            .filter(|check| check.secret_key == key)
            .map(|check| &check.state)
    }

    pub fn check_description(&self) -> String {
        if !self.can_check_permission {
            return copy::CANNOT_CHECK_SECRETS.to_owned();
        }
        match self.current_check() {
            None => copy::CHECK_SECRET_HINT.to_owned(),
            Some(SecretCheck::Checking) => copy::CHECKING_SECRET.to_owned(),
            Some(SecretCheck::Resolved) => copy::SECRET_RESOLVED.to_owned(),
            Some(SecretCheck::Failed(detail)) => detail.clone(),
        }
    }

    pub fn check_aria_label(&self) -> String {
        let label = self.check_button_label();
        match self.current_check() {
            Some(SecretCheck::Failed(detail)) => copy::CHECK_FAILED
                .replace("{label}", &label)
                .replace("{detail}", detail.as_str()),
            Some(SecretCheck::Resolved) => copy::CHECK_RESOLVED.replace("{label}", &label),
            _ => label,
        }
    }

    pub fn start_check(
        &mut self,
        environment_id: &str,
        on_action: &OnAction,
        disabled: bool,
    ) -> Option<(String, u64)> {
        if disabled
            || !self.can_check_capability
            || !self.can_check_permission
            || self.pending_provider.is_some()
            || self.rejected_reference.is_some()
        {
            return None;
        }
        let secret = self.secret.clone()?;
        let key = secret_key(&secret.provider, &secret.reference);
        if self
            .current_check()
            .is_some_and(|check| *check == SecretCheck::Checking)
        {
            return None;
        }
        self.generation = self.generation.wrapping_add(1);
        let generation = self.generation;
        self.check = Some(SecretCheckState {
            secret_key: key.clone(),
            state: SecretCheck::Checking,
        });
        on_action(SecretAction::CheckSecret {
            environment_id: environment_id.to_owned(),
            source: secret,
        });
        Some((key, generation))
    }

    pub fn finish_check(&mut self, key: &str, generation: u64, result: Result<(), String>) -> bool {
        if generation != self.generation {
            return false;
        }
        let Some(check) = &mut self.check else {
            return false;
        };
        if check.secret_key != key || check.state != SecretCheck::Checking {
            return false;
        }
        check.state = match result {
            Ok(()) => SecretCheck::Resolved,
            Err(detail) => SecretCheck::Failed(detail),
        };
        true
    }
}

pub struct SecretsScreen {
    theme: Theme,
    model: SecretsModel,
    on_action: OnAction,
}

impl SecretsScreen {
    pub fn new(theme: Theme, model: SecretsModel, on_action: OnAction) -> Self {
        Self {
            theme,
            model,
            on_action,
        }
    }

    pub fn model(&self) -> &SecretsModel {
        &self.model
    }

    fn button(
        &self,
        id: &str,
        label: &str,
        theme: &Theme,
        cx: &mut Context<Self>,
        on_click: impl Fn(&mut Self, &mut Context<Self>) + 'static,
    ) -> AnyElement {
        div()
            .id(SharedString::from(id.to_owned()))
            .px_2()
            .py_1()
            .rounded(theme.sizes.radius_sm)
            .border_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.secondary)
            .text_color(theme.colors.secondary_foreground)
            .text_size(theme.typography.text_2xs)
            .cursor_pointer()
            .child(label.to_owned())
            .on_click(
                cx.listener(move |this, _: &ClickEvent, _: &mut Window, cx| {
                    on_click(this, cx);
                }),
            )
            .into_any_element()
    }

    fn section(&self, theme: &Theme, children: Vec<AnyElement>) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .rounded(theme.sizes.radius_xl)
            .border_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.card)
            .px_4()
            .children(children)
            .into_any_element()
    }

    fn message(&self, theme: &Theme, text: &str) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .rounded(theme.sizes.radius_xl)
            .border_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.card)
            .px_4()
            .py_3()
            .text_size(theme.typography.text_2xs)
            .text_color(theme.colors.muted_foreground)
            .child(text.to_owned())
            .into_any_element()
    }

    fn render_row(
        &self,
        theme: &Theme,
        title: String,
        description: Option<String>,
        description_element: Option<AnyElement>,
        control: AnyElement,
    ) -> AnyElement {
        let mut content = div().flex().flex_col().gap_1().child(div().child(title));
        if let Some(description) = description {
            content = content.child(
                div()
                    .text_size(theme.typography.text_2xs)
                    .text_color(theme.colors.muted_foreground)
                    .child(description),
            );
        }
        if let Some(description_element) = description_element {
            content = content.child(description_element);
        }
        div()
            .flex()
            .justify_between()
            .items_center()
            .gap_3()
            .py_3()
            .border_b_1()
            .border_color(theme.colors.border)
            .child(content)
            .child(control)
            .into_any_element()
    }

    fn render_provider_row(
        &self,
        theme: &Theme,
        entry: &SecretProviderEntry,
        read_only: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let classified = classify_secret_provider(&entry.config);
        let supported = matches!(&classified, ClassifiedSecretProvider::OnePassword { .. });
        let mut description_element: Option<AnyElement> = None;
        let mut description: Option<String> = None;
        if supported {
            let account = self.model.account_display(entry).unwrap_or_default();
            let label = format!("{} ·", copy::ONE_PASSWORD_LABEL);
            let mut line = div()
                .flex()
                .items_center()
                .gap_1()
                .text_size(theme.typography.text_2xs)
                .text_color(theme.colors.muted_foreground)
                .child(label);
            if !account.is_empty() {
                let id = entry.id.clone();
                line = line.child(
                    div()
                        .id(SharedString::from(format!("account-{}", entry.id)))
                        .cursor_pointer()
                        .child(account)
                        .on_click(
                            cx.listener(move |this, _: &ClickEvent, _: &mut Window, cx| {
                                this.model.toggle_account_reveal(&id);
                                cx.notify();
                            }),
                        ),
                );
            }
            description_element = Some(line.into_any_element());
        } else {
            description = Some(copy::UNSUPPORTED_PROVIDER.replace("{kind}", &entry.config.kind));
        }
        let mut control = div().flex().items_center().gap_1();
        if !read_only {
            if supported {
                let id = entry.id.clone();
                control = control.child(self.button(
                    &format!("edit-{}", entry.id),
                    copy::EDIT,
                    theme,
                    cx,
                    move |this, cx| {
                        this.model.open_edit(&id);
                        cx.notify();
                    },
                ));
            }
            let id = entry.id.clone();
            control = control.child(self.button(
                &format!("remove-{}", entry.id),
                copy::REMOVE,
                theme,
                cx,
                move |this, cx| {
                    this.model.request_remove(&id);
                    cx.notify();
                },
            ));
        }
        self.render_row(
            theme,
            entry.config.label.clone(),
            description,
            description_element,
            control.into_any_element(),
        )
    }

    fn render_dialog(
        &self,
        theme: &Theme,
        dialog: &SecretDialog,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let issues = self.model.visible_dialog_issues();
        let title = match &dialog.target {
            SecretProviderTarget::Add => copy::ADD_ONE_PASSWORD.to_owned(),
            SecretProviderTarget::Edit(_) => copy::EDIT_PROVIDER.replace(
                "{label}",
                dialog.existing_label.as_deref().unwrap_or_default(),
            ),
        };
        let mut fields: Vec<AnyElement> = Vec::new();
        fields.push(self.text_field(
            theme,
            copy::NAME,
            if dialog.draft.name.is_empty() {
                copy::NAME_PLACEHOLDER
            } else {
                dialog.draft.name.as_str()
            },
        ));
        if let Some(error) = &issues.name {
            fields.push(
                div()
                    .text_size(theme.typography.text_2xs)
                    .text_color(theme.colors.destructive)
                    .child(error.clone())
                    .into_any_element(),
            );
        }
        fields.push(self.text_field(
            theme,
            copy::ACCOUNT,
            if dialog.draft.account.is_empty() {
                copy::ACCOUNT_PLACEHOLDER
            } else {
                dialog.draft.account.as_str()
            },
        ));
        if let Some(error) = &issues.account {
            fields.push(
                div()
                    .text_size(theme.typography.text_2xs)
                    .text_color(theme.colors.destructive)
                    .child(error.clone())
                    .into_any_element(),
            );
        }
        fields.push(
            div()
                .text_size(theme.typography.text_2xs)
                .text_color(theme.colors.muted_foreground)
                .child(copy::ACCOUNT_HELP)
                .into_any_element(),
        );
        let save_label = match &dialog.target {
            SecretProviderTarget::Add => copy::ADD_PROVIDER,
            SecretProviderTarget::Edit(_) => copy::SAVE_CHANGES,
        };
        div()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .rounded(theme.sizes.radius_xl)
            .border_1()
            .border_color(theme.colors.border)
            .bg(theme.colors.card)
            .child(title)
            .child(
                div()
                    .text_size(theme.typography.text_2xs)
                    .text_color(theme.colors.muted_foreground)
                    .child(
                        copy::DIALOG_DESCRIPTION
                            .replace("{environmentLabel}", &dialog.environment_label),
                    ),
            )
            .children(fields)
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap_2()
                    .child(self.button(
                        "secret-dialog-cancel",
                        copy::CANCEL,
                        theme,
                        cx,
                        |this, cx| {
                            this.model.close_dialog();
                            cx.notify();
                        },
                    ))
                    .child(
                        self.button("secret-dialog-save", save_label, theme, cx, |this, cx| {
                            this.model.save_dialog(&this.on_action);
                            cx.notify();
                        }),
                    ),
            )
            .into_any_element()
    }

    fn render_remove_confirm(
        &self,
        theme: &Theme,
        target: &RemoveTarget,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let description = if target.uses.is_empty() {
            copy::NOTHING_READS.replace("{label}", &target.label)
        } else {
            copy::THESE_READ.replace("{label}", &target.label)
        };
        let mut content: Vec<AnyElement> = Vec::new();
        content.push(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .child(copy::REMOVE_CONFIRM.replace("{label}", &target.label))
                .child(
                    div()
                        .text_size(theme.typography.text_2xs)
                        .text_color(theme.colors.muted_foreground)
                        .child(description),
                )
                .into_any_element(),
        );
        if !target.uses.is_empty() {
            content.push(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .max_h(px(192.0))
                    .id(SharedString::from("secret-remove-uses"))
                    .overflow_y_scroll()
                    .children(target.uses.iter().map(|usage| {
                        div()
                            .text_size(theme.typography.text_2xs)
                            .child(usage.label.clone())
                            .into_any_element()
                    }))
                    .into_any_element(),
            );
        }
        content.push(
            div()
                .flex()
                .justify_end()
                .gap_2()
                .child(self.button(
                    "secret-remove-cancel",
                    copy::CANCEL,
                    theme,
                    cx,
                    |this, cx| {
                        this.model.cancel_remove();
                        cx.notify();
                    },
                ))
                .child(self.button(
                    "secret-remove-confirm",
                    copy::REMOVE_PROVIDER,
                    theme,
                    cx,
                    |this, cx| {
                        this.model.confirm_remove(&this.on_action);
                        cx.notify();
                    },
                ))
                .into_any_element(),
        );
        div()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .rounded(theme.sizes.radius_md)
            .border_1()
            .border_color(theme.colors.destructive)
            .bg(theme.colors.card)
            .children(content)
            .into_any_element()
    }

    fn text_field(&self, theme: &Theme, label: &'static str, value: &str) -> AnyElement {
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(label)
            .child(
                div()
                    .px_2()
                    .py_1()
                    .rounded(theme.sizes.radius_sm)
                    .border_1()
                    .border_color(theme.colors.border)
                    .child(value.to_owned()),
            )
            .into_any_element()
    }
}

impl Render for SecretsScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme.clone();
        let body_size = theme.typography.interface_size;
        let state = self.model.state();
        let mut content: Vec<AnyElement> = Vec::new();
        let mut header = div()
            .flex()
            .justify_between()
            .items_center()
            .child(div().text_size(px(20.0)).child(copy::SECRETS));
        if self.model.can_edit() {
            header = header.child(self.button(
                "secret-add-provider",
                copy::ADD_PROVIDER,
                &theme,
                cx,
                |this, cx| {
                    this.model.open_add();
                    cx.notify();
                },
            ));
        }
        content.push(header.into_any_element());
        match &state {
            SecretsScreenState::Disconnected => {
                content.push(self.message(&theme, copy::CONNECT_DISCONNECTED));
            }
            SecretsScreenState::NeedsUpdate => {
                let label = self
                    .model
                    .environment()
                    .map(|environment| environment.label.clone())
                    .unwrap_or_default();
                let text = copy::UPDATE_NEEDED.replace("{environment.label}", &label);
                content.push(self.message(&theme, text.as_str()));
            }
            SecretsScreenState::Loading => {
                content.push(self.message(&theme, copy::LOADING));
            }
            SecretsScreenState::Failed(error) => {
                let mut rows = vec![self.render_row(
                    &theme,
                    error.clone(),
                    None,
                    None,
                    div().into_any_element(),
                )];
                rows.push(
                    div()
                        .flex()
                        .justify_end()
                        .py_2()
                        .child(self.button(
                            "secret-refresh",
                            copy::RETRY,
                            &theme,
                            cx,
                            |this, cx| {
                                this.model.refresh(&this.on_action);
                                cx.notify();
                            },
                        ))
                        .into_any_element(),
                );
                content.push(self.section(&theme, rows));
            }
            SecretsScreenState::Loaded { read_only, .. } => {
                let read_only = *read_only;
                if let Some(environment) = self.model.environment().cloned() {
                    if environment.project_scoped {
                        content.push(self.message(&theme, copy::PROJECT_SCOPED_NOTE));
                    }
                    if environment.providers.is_empty() {
                        let rows = vec![self.render_row(
                            &theme,
                            copy::NO_SECRET_PROVIDERS.to_owned(),
                            Some(copy::NO_SECRET_PROVIDERS_DESCRIPTION.to_owned()),
                            None,
                            div().into_any_element(),
                        )];
                        content.push(self.section(&theme, rows));
                    } else {
                        let rows: Vec<AnyElement> = environment
                            .providers
                            .iter()
                            .map(|entry| self.render_provider_row(&theme, entry, read_only, cx))
                            .collect();
                        content.push(self.section(&theme, rows));
                    }
                    if !read_only {
                        if let Some(target) = self.model.remove_target.clone() {
                            content.push(self.render_remove_confirm(&theme, &target, cx));
                        }
                        if let Some(dialog) = self.model.dialog.clone() {
                            content.push(self.render_dialog(&theme, &dialog, cx));
                        }
                    }
                }
            }
        }
        if let Some(error) = &self.model.toast_error {
            content.push(
                div()
                    .text_color(theme.colors.destructive)
                    .child(error.clone())
                    .into_any_element(),
            );
        }
        div()
            .id("settings-secrets")
            .size_full()
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground)
            .text_size(body_size)
            .child(
                div()
                    .max_w(px(900.0))
                    .mx_auto()
                    .p_6()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .children(content),
            )
    }
}

pub fn open_screen(
    cx: &mut App,
    theme: Theme,
    model: SecretsModel,
    on_action: OnAction,
) -> Task<Result<(AnyWindowHandle, Entity<SecretsScreen>)>> {
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds {
            origin: Default::default(),
            size: size(px(900.0), px(820.0)),
        })),
        ..Default::default()
    };
    gpui_kit::open_window(options, cx, move |_, cx| {
        let theme = theme.clone();
        let model = model.clone();
        let on_action = Arc::clone(&on_action);
        cx.new(move |_| SecretsScreen::new(theme, model, on_action))
    })
}

/// The screen is written against recorded data. It opens the web app until it reads the server.
pub const SCREEN_ID: &str = "S21";
pub const IMPLEMENTED: bool = false;

pub fn render(
    shell: &mut crate::shell::Shell,
    window: &mut gpui_kit::Window,
    cx: &mut gpui_kit::Context<crate::shell::Shell>,
) -> gpui_kit::AnyElement {
    crate::shell::render_placeholder(shell, window, cx)
}

#[cfg(test)]
#[allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#[path = "tests.rs"]
mod tests;
