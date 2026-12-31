//! Settings ÃƒÆ’Ã†â€™Ãƒâ€ Ã¢â‚¬â„¢ÃƒÆ’Ã¢â‚¬Â ÃƒÂ¢Ã¢â€šÂ¬Ã¢â€žÂ¢ÃƒÆ’Ã†â€™ÃƒÂ¢Ã¢â€šÂ¬Ã…Â¡ÃƒÆ’Ã¢â‚¬Å¡Ãƒâ€šÃ‚Â¢ÃƒÆ’Ã†â€™Ãƒâ€ Ã¢â‚¬â„¢ÃƒÆ’Ã¢â‚¬Å¡Ãƒâ€šÃ‚Â¢ÃƒÆ’Ã†â€™Ãƒâ€šÃ‚Â¢ÃƒÆ’Ã‚Â¢ÃƒÂ¢Ã¢â‚¬Å¡Ã‚Â¬Ãƒâ€¦Ã‚Â¡ÃƒÆ’Ã¢â‚¬Å¡Ãƒâ€šÃ‚Â¬ÃƒÆ’Ã†â€™ÃƒÂ¢Ã¢â€šÂ¬Ã…Â¡ÃƒÆ’Ã¢â‚¬Å¡Ãƒâ€šÃ‚Â ÃƒÆ’Ã†â€™Ãƒâ€ Ã¢â‚¬â„¢ÃƒÆ’Ã¢â‚¬Å¡Ãƒâ€šÃ‚Â¢ÃƒÆ’Ã†â€™Ãƒâ€šÃ‚Â¢ÃƒÆ’Ã‚Â¢ÃƒÂ¢Ã¢â‚¬Å¡Ã‚Â¬Ãƒâ€¦Ã‚Â¡ÃƒÆ’Ã¢â‚¬Å¡Ãƒâ€šÃ‚Â¬ÃƒÆ’Ã†â€™Ãƒâ€šÃ‚Â¢ÃƒÆ’Ã‚Â¢ÃƒÂ¢Ã¢â‚¬Å¡Ã‚Â¬Ãƒâ€¦Ã‚Â¾ÃƒÆ’Ã¢â‚¬Å¡Ãƒâ€šÃ‚Â¢ Source control, following `SourceControlSettings.tsx`,
//! `SourceControlAccountSettings.tsx`, `SourceControlTokenSettings.tsx`,
//! `SourceControlWritingSettings.tsx`, `PullRequestRoutingSettings.tsx` and
//! `SourceControlAccountSettings.logic.ts`.
//!
//! The screen reads recorded data from `fixture.json`, routes every mutation through
//! `SourceControlModel::perform_command`, takes its tokens from `crate::theme::Theme` (F2), and
//! draws its controls with `crate::ui` (F3). Long provider lists draw only the rows near the
//! viewport.

pub mod strings;

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::sync::Arc;

use gpui_kit::component::IconName;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Map, Value, json};

use crate::theme::Theme;
use crate::ui::{
    Badge, BadgeSize, BadgeVariant, Button, ButtonSize, ButtonVariant, Empty, EmptyMediaVariant,
    FoldedSettingsSection, IconButton, InputField, InputSize, SettingsPageContainer, SettingsRow,
    SettingsSection, Skeleton, SkeletonShape, Switch, TextareaField, ToastData, ToastPosition,
    ToastStack, ToastType,
};

pub use strings as copy;

pub const ESTIMATED_PROVIDER_ROW_PX: f32 = 67.0;
pub const PROVIDER_OVERSCAN_PX: f32 = 1200.0;
pub const TOKEN_ALPHABET: &str = "abcdefghjkmnpqrstuvwxyz23456789";

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ActionOutcome {
    Success,
    Failure(String),
    Interrupted,
}

pub type OnCommand = Arc<dyn Fn(&SourceControlCommand) -> ActionOutcome + Send + Sync>;
pub type OnRefresh = Arc<dyn Fn() + Send + Sync>;

#[derive(Clone, Debug, PartialEq)]
pub enum SourceControlCommand {
    ScanEnvironment {
        environment_id: String,
    },
    UpdateSettings {
        environment_id: String,
        patch: Value,
    },
    SetPullRequestRoutingPermission {
        environment_id: String,
        permission: PullRequestPermission,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PullRequestPermission {
    Off,
    Read,
    ReadWrite,
}

impl PullRequestPermission {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Read => "read",
            Self::ReadWrite => "read-write",
        }
    }

    pub fn parse(value: &str) -> Self {
        match value {
            "read" => Self::Read,
            "read-write" => Self::ReadWrite,
            _ => Self::Off,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Off => copy::PR_ROUTING_OFF,
            Self::Read => copy::PR_ROUTING_READ,
            Self::ReadWrite => copy::PR_ROUTING_READ_WRITE,
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::Off => Self::Read,
            Self::Read => Self::ReadWrite,
            Self::ReadWrite => Self::Off,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum SecretValue {
    Text(String),
    Reference { provider: String, reference: String },
}

impl SecretValue {
    fn from_json(value: &Value) -> Option<Self> {
        if let Some(text) = value.as_str() {
            return Some(Self::Text(text.to_owned()));
        }
        let provider = value.get("provider").and_then(Value::as_str)?;
        let reference = value.get("reference").and_then(Value::as_str)?;
        Some(Self::Reference {
            provider: provider.to_owned(),
            reference: reference.to_owned(),
        })
    }

    fn to_json(&self) -> Value {
        match self {
            Self::Text(text) => Value::String(text.clone()),
            Self::Reference {
                provider,
                reference,
            } => json!({ "provider": provider, "reference": reference }),
        }
    }

    pub fn is_reference(&self) -> bool {
        matches!(self, Self::Reference { .. })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostChoice {
    pub enabled: bool,
    pub account: Option<String>,
}

impl Default for HostChoice {
    fn default() -> Self {
        Self {
            enabled: true,
            account: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct HostSettings {
    pub hosts: BTreeMap<String, HostChoice>,
    pub tokens: BTreeMap<String, SecretValue>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DiscoveredAccount {
    pub host: String,
    pub account: String,
    pub active: bool,
    pub authenticated: bool,
    pub environment_variable: Option<String>,
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AuthStatus {
    Authenticated,
    Unauthenticated,
    Unknown,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProviderAuth {
    pub status: AuthStatus,
    pub account: Option<String>,
    pub detail: Option<String>,
    pub accounts: Vec<DiscoveredAccount>,
}

impl ProviderAuth {
    pub fn label(&self) -> &'static str {
        match self.status {
            AuthStatus::Authenticated => copy::AUTHENTICATED,
            AuthStatus::Unauthenticated => copy::NOT_AUTHENTICATED,
            AuthStatus::Unknown => copy::STATUS_UNKNOWN,
        }
    }

    pub fn has_authenticated_accounts(&self) -> bool {
        self.accounts.iter().any(|entry| entry.authenticated)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct VcsDiscoveryItem {
    pub kind: String,
    pub label: String,
    pub version: Option<String>,
    pub implemented: bool,
    pub status: String,
    pub install_hint: Option<String>,
}

impl VcsDiscoveryItem {
    pub fn is_available(&self) -> bool {
        self.implemented && self.status == "available"
    }

    pub fn is_coming_soon(&self) -> bool {
        !self.implemented
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProviderCredentials {
    pub cli_name: String,
    pub cli_label: String,
    pub token_env_var: String,
    pub login_command: String,
    pub token_access: String,
    pub public_host: Option<String>,
    pub new_token_url: String,
}

impl ProviderCredentials {
    pub fn token_access_label(&self, kind: &str) -> String {
        if kind == "github" {
            copy::GITHUB_TOKEN_ACCESS.to_owned()
        } else {
            self.token_access.clone()
        }
    }

    pub fn new_token_url(&self, host: &str) -> String {
        let host = if host.is_empty() {
            self.public_host.as_deref().unwrap_or_default()
        } else {
            host
        };
        self.new_token_url.replace("{host}", host)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProviderDiscoveryItem {
    pub kind: String,
    pub label: String,
    pub version: Option<String>,
    pub status: String,
    pub executable: String,
    pub install_hint: Option<String>,
    pub app_sign_in: bool,
    pub auth: ProviderAuth,
    pub credentials: ProviderCredentials,
    pub host_settings: HostSettings,
}

impl ProviderDiscoveryItem {
    pub fn is_available(&self) -> bool {
        self.status == "available"
    }

    pub fn status_dot_color(&self) -> &'static str {
        if self.is_available() && self.auth.status == AuthStatus::Authenticated {
            "success"
        } else {
            "muted"
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct HostAccountGroup {
    pub host: String,
    pub active_account: Option<String>,
    pub selectable: Vec<String>,
    pub broken: Vec<DiscoveredAccount>,
    pub environment_variable: Option<String>,
}

pub fn group_host_accounts(accounts: &[DiscoveredAccount]) -> Vec<HostAccountGroup> {
    let mut hosts: Vec<&str> = Vec::new();
    for entry in accounts {
        if !hosts.contains(&entry.host.as_str()) {
            hosts.push(&entry.host);
        }
    }
    hosts
        .into_iter()
        .map(|host| {
            let entries: Vec<&DiscoveredAccount> =
                accounts.iter().filter(|entry| entry.host == host).collect();
            let stored: Vec<&DiscoveredAccount> = entries
                .iter()
                .copied()
                .filter(|entry| entry.environment_variable.is_none())
                .collect();
            let selectable: Vec<&DiscoveredAccount> = stored
                .iter()
                .copied()
                .filter(|entry| entry.authenticated)
                .collect();
            let active_account = selectable
                .iter()
                .find(|entry| entry.active)
                .or_else(|| selectable.first())
                .map(|entry| entry.account.clone());
            let environment_variable = entries
                .iter()
                .find(|entry| entry.environment_variable.is_some())
                .and_then(|entry| entry.environment_variable.clone());
            HostAccountGroup {
                host: host.to_owned(),
                active_account,
                selectable: selectable
                    .iter()
                    .map(|entry| entry.account.clone())
                    .collect(),
                broken: stored
                    .iter()
                    .copied()
                    .filter(|entry| !entry.authenticated)
                    .cloned()
                    .collect(),
                environment_variable,
            }
        })
        .collect()
}

pub fn next_host_account_choices(
    current: &BTreeMap<String, HostChoice>,
    host: &str,
    enabled: Option<bool>,
    account: Option<Option<String>>,
) -> BTreeMap<String, HostChoice> {
    let previous = current.get(host).cloned().unwrap_or_default();
    let next_enabled = enabled.unwrap_or(previous.enabled);
    let next_account = match account {
        Some(Some(account)) => Some(account),
        Some(None) => None,
        None => previous.account.clone(),
    };
    let mut next = current.clone();
    if next_enabled && next_account.is_none() {
        next.remove(host);
    } else {
        next.insert(
            host.to_owned(),
            HostChoice {
                enabled: next_enabled,
                account: next_account,
            },
        );
    }
    next
}

pub fn redacted_placeholder(value: &str) -> String {
    fn imul(a: u32, b: u32) -> u32 {
        ((u64::from(a) * u64::from(b)) & 0xffff_ffff) as u32
    }
    let mut state: u32 = 0x811c_9dc5;
    for unit in value.encode_utf16() {
        state ^= u32::from(unit);
        state = imul(state, 0x0100_0193);
    }
    let mut out = String::new();
    for ch in value.chars() {
        if matches!(ch, '@' | '.' | '-' | '_') {
            out.push(ch);
            continue;
        }
        state = imul(state ^ (state >> 13), 0x85eb_ca6b);
        state = imul(state ^ (state >> 16), 0xc2b2_ae35);
        let signed = state as i32;
        let magnitude = signed.unsigned_abs() as usize;
        out.push(
            TOKEN_ALPHABET
                .chars()
                .nth(magnitude % TOKEN_ALPHABET.len())
                .unwrap_or('x'),
        );
    }
    out
}

pub fn has_token(token: Option<&SecretValue>) -> bool {
    match token {
        Some(SecretValue::Text(text)) => !text.is_empty(),
        Some(SecretValue::Reference { .. }) => true,
        None => false,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum WritingStyleMode {
    #[default]
    RepoConventions,
    ConventionalCommits,
    Custom,
}

impl WritingStyleMode {
    pub fn from_str(value: &str) -> Self {
        match value {
            "conventional_commits" => Self::ConventionalCommits,
            "custom" => Self::Custom,
            _ => Self::RepoConventions,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::RepoConventions => "repo_conventions",
            Self::ConventionalCommits => "conventional_commits",
            Self::Custom => "custom",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::RepoConventions => copy::REPOSITORY_CONVENTIONS,
            Self::ConventionalCommits => copy::CONVENTIONAL_COMMITS,
            Self::Custom => copy::CUSTOM_INSTRUCTIONS,
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Self::RepoConventions => copy::REPOSITORY_CONVENTIONS_DESCRIPTION,
            Self::ConventionalCommits => copy::CONVENTIONAL_COMMITS_DESCRIPTION,
            Self::Custom => copy::CUSTOM_INSTRUCTIONS_DESCRIPTION,
        }
    }

    pub fn next(self) -> Self {
        match self {
            Self::RepoConventions => Self::ConventionalCommits,
            Self::ConventionalCommits => Self::Custom,
            Self::Custom => Self::RepoConventions,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct WritingStyleSettings {
    pub mode: WritingStyleMode,
    pub custom_instructions: String,
    pub follow_change_request_templates: bool,
}

impl Default for WritingStyleSettings {
    fn default() -> Self {
        Self {
            mode: WritingStyleMode::RepoConventions,
            custom_instructions: String::new(),
            follow_change_request_templates: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct WritingMixed {
    pub mode: bool,
    pub custom_instructions: bool,
    pub follow_change_request_templates: bool,
}

impl WritingMixed {
    pub fn writing_style_mixed(&self) -> bool {
        self.mode || self.custom_instructions
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelSelection {
    pub instance_id: String,
    pub model: String,
}

impl ModelSelection {
    pub fn label(&self) -> String {
        format!(
            "{} ÃƒÆ’Ã†â€™Ãƒâ€ Ã¢â‚¬â„¢ÃƒÆ’Ã¢â‚¬Â ÃƒÂ¢Ã¢â€šÂ¬Ã¢â€žÂ¢ÃƒÆ’Ã†â€™Ãƒâ€šÃ‚Â¢ÃƒÆ’Ã‚Â¢ÃƒÂ¢Ã¢â€šÂ¬Ã…Â¡Ãƒâ€šÃ‚Â¬ÃƒÆ’Ã¢â‚¬Â¦Ãƒâ€šÃ‚Â¡ÃƒÆ’Ã†â€™Ãƒâ€ Ã¢â‚¬â„¢ÃƒÆ’Ã‚Â¢ÃƒÂ¢Ã¢â‚¬Å¡Ã‚Â¬Ãƒâ€¦Ã‚Â¡ÃƒÆ’Ã†â€™ÃƒÂ¢Ã¢â€šÂ¬Ã…Â¡ÃƒÆ’Ã¢â‚¬Å¡Ãƒâ€šÃ‚Â· {}",
            self.instance_id, self.model
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextGenerationProvider {
    pub instance_id: String,
    pub label: String,
    pub default_model: String,
    pub models: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoutingEnvironment {
    pub environment_id: String,
    pub label: String,
    pub connected: bool,
    pub permission: PullRequestPermission,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SourceControlViewState {
    NoEnvironment,
    Loading,
    Failed,
    NoPermission,
    Empty,
    Ready,
}

#[derive(Clone, Debug)]
pub struct SourceControlModel {
    pub environment_id: Option<String>,
    pub environment_label: String,
    pub connected_environments: usize,
    pub aggregate: bool,
    pub can_read: bool,
    pub can_update_settings: bool,
    pub disconnected: bool,
    pub is_loading: bool,
    pub error: Option<String>,
    pub version_control_systems: Vec<VcsDiscoveryItem>,
    pub providers: Vec<ProviderDiscoveryItem>,
    pub offered_source_control_providers: BTreeMap<String, bool>,
    pub writing_style: WritingStyleSettings,
    pub writing_mixed: WritingMixed,
    pub review_guides_enabled: bool,
    pub review_guide_instructions: String,
    pub review_guide_instructions_mixed: bool,
    pub review_guide_model_selection: Option<ModelSelection>,
    pub review_guide_model_mixed: bool,
    pub source_control_writer_model_selection: Option<ModelSelection>,
    pub source_control_writer_model_mixed: bool,
    pub text_generation_providers: Vec<TextGenerationProvider>,
    pub environments: Vec<RoutingEnvironment>,
    pub pending_keys: BTreeSet<String>,
    pub toasts: Vec<ToastData>,
}

fn string(value: &Value, key: &str) -> Option<String> {
    value.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn bool_or(value: &Value, key: &str, default: bool) -> bool {
    value.get(key).and_then(Value::as_bool).unwrap_or(default)
}

fn parse_accounts(value: Option<&Value>) -> Vec<DiscoveredAccount> {
    value
        .and_then(Value::as_array)
        .map(|entries| {
            entries
                .iter()
                .filter_map(|entry| {
                    Some(DiscoveredAccount {
                        host: string(entry, "host")?,
                        account: string(entry, "account")?,
                        active: bool_or(entry, "active", false),
                        authenticated: bool_or(entry, "authenticated", false),
                        environment_variable: string(entry, "environmentVariable"),
                        error: string(entry, "error"),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn parse_auth(value: &Value) -> ProviderAuth {
    let status = match string(value, "status").as_deref() {
        Some("authenticated") => AuthStatus::Authenticated,
        Some("unauthenticated") => AuthStatus::Unauthenticated,
        _ => AuthStatus::Unknown,
    };
    ProviderAuth {
        status,
        account: string(value, "account"),
        detail: string(value, "detail"),
        accounts: parse_accounts(value.get("accounts")),
    }
}

fn parse_host_settings(value: Option<&Value>) -> HostSettings {
    let mut settings = HostSettings::default();
    let Some(value) = value else {
        return settings;
    };
    if let Some(hosts) = value.get("hosts").and_then(Value::as_object) {
        for (host, choice) in hosts {
            settings.hosts.insert(
                host.clone(),
                HostChoice {
                    enabled: bool_or(choice, "enabled", true),
                    account: string(choice, "account"),
                },
            );
        }
    }
    if let Some(tokens) = value.get("tokens").and_then(Value::as_object) {
        for (host, token) in tokens {
            if let Some(secret) = SecretValue::from_json(token) {
                settings.tokens.insert(host.clone(), secret);
            }
        }
    }
    settings
}

fn parse_provider(value: &Value) -> Option<ProviderDiscoveryItem> {
    let credentials_value = value.get("credentials").cloned().unwrap_or(Value::Null);
    let credentials = ProviderCredentials {
        cli_name: string(&credentials_value, "cliName").unwrap_or_default(),
        cli_label: string(&credentials_value, "cliLabel").unwrap_or_default(),
        token_env_var: string(&credentials_value, "tokenEnvVar").unwrap_or_default(),
        login_command: string(&credentials_value, "loginCommand").unwrap_or_default(),
        token_access: string(&credentials_value, "tokenAccess").unwrap_or_default(),
        public_host: string(&credentials_value, "publicHost"),
        new_token_url: string(&credentials_value, "newTokenUrl").unwrap_or_default(),
    };
    Some(ProviderDiscoveryItem {
        kind: string(value, "kind")?,
        label: string(value, "label")?,
        version: string(value, "version"),
        status: string(value, "status").unwrap_or_else(|| "unavailable".into()),
        executable: string(value, "executable").unwrap_or_default(),
        install_hint: string(value, "installHint"),
        app_sign_in: bool_or(value, "appSignIn", false),
        auth: value.get("auth").map(parse_auth).unwrap_or(ProviderAuth {
            status: AuthStatus::Unknown,
            account: None,
            detail: None,
            accounts: Vec::new(),
        }),
        credentials,
        host_settings: parse_host_settings(value.get("hostSettings")),
    })
}

fn parse_model_selection(value: Option<&Value>) -> Option<ModelSelection> {
    let value = value?;
    Some(ModelSelection {
        instance_id: string(value, "instanceId")?,
        model: string(value, "model")?,
    })
}

fn model_selection_json(selection: Option<&ModelSelection>) -> Value {
    match selection {
        Some(selection) => json!({
            "instanceId": selection.instance_id.clone(),
            "model": selection.model.clone()
        }),
        None => Value::Null,
    }
}

impl SourceControlModel {
    pub fn from_fixture(value: &Value) -> Self {
        let version_control_systems = value
            .get("versionControlSystems")
            .and_then(Value::as_array)
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(|entry| {
                        Some(VcsDiscoveryItem {
                            kind: string(entry, "kind")?,
                            label: string(entry, "label")?,
                            version: string(entry, "version"),
                            implemented: bool_or(entry, "implemented", false),
                            status: string(entry, "status").unwrap_or_else(|| "unavailable".into()),
                            install_hint: string(entry, "installHint"),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let providers = value
            .get("sourceControlProviders")
            .and_then(Value::as_array)
            .map(|entries| entries.iter().filter_map(parse_provider).collect())
            .unwrap_or_default();
        let offered = value
            .get("offeredSourceControlProviders")
            .and_then(Value::as_object)
            .map(|map| {
                map.iter()
                    .filter_map(|(kind, value)| Some((kind.clone(), value.as_bool()?)))
                    .collect()
            })
            .unwrap_or_default();
        let style_value = value.get("writingStyle").cloned().unwrap_or(Value::Null);
        let writing_style = WritingStyleSettings {
            mode: WritingStyleMode::from_str(
                string(&style_value, "mode")
                    .as_deref()
                    .unwrap_or("repo_conventions"),
            ),
            custom_instructions: string(&style_value, "customInstructions").unwrap_or_default(),
            follow_change_request_templates: bool_or(
                &style_value,
                "followChangeRequestTemplates",
                true,
            ),
        };
        let mixed_value = value.get("writingMixed").cloned().unwrap_or(Value::Null);
        let writing_mixed = WritingMixed {
            mode: bool_or(&mixed_value, "mode", false),
            custom_instructions: bool_or(&mixed_value, "customInstructions", false),
            follow_change_request_templates: bool_or(
                &mixed_value,
                "followChangeRequestTemplates",
                false,
            ),
        };
        let text_generation_providers = value
            .get("textGenerationProviders")
            .and_then(Value::as_array)
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(|entry| {
                        Some(TextGenerationProvider {
                            instance_id: string(entry, "instanceId")?,
                            label: string(entry, "label")?,
                            default_model: string(entry, "defaultModel")?,
                            models: entry
                                .get("models")
                                .and_then(Value::as_array)
                                .map(|models| {
                                    models
                                        .iter()
                                        .filter_map(Value::as_str)
                                        .map(str::to_owned)
                                        .collect()
                                })
                                .unwrap_or_default(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let environments = value
            .get("environments")
            .and_then(Value::as_array)
            .map(|entries| {
                entries
                    .iter()
                    .filter_map(|entry| {
                        Some(RoutingEnvironment {
                            environment_id: string(entry, "environmentId")?,
                            label: string(entry, "label")?,
                            connected: bool_or(entry, "connected", true),
                            permission: PullRequestPermission::parse(
                                string(entry, "permission").as_deref().unwrap_or("off"),
                            ),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self {
            environment_id: string(value, "environmentId"),
            environment_label: string(value, "environmentLabel").unwrap_or_default(),
            connected_environments: value
                .get("connectedEnvironments")
                .and_then(Value::as_u64)
                .unwrap_or(0) as usize,
            aggregate: bool_or(value, "aggregate", false),
            can_read: bool_or(value, "canRead", true),
            can_update_settings: bool_or(value, "canUpdateSettings", true),
            disconnected: bool_or(value, "disconnected", false),
            is_loading: bool_or(value, "isLoading", false),
            error: string(value, "error"),
            version_control_systems,
            providers,
            offered_source_control_providers: offered,
            writing_style,
            writing_mixed,
            review_guides_enabled: bool_or(value, "reviewGuidesEnabled", false),
            review_guide_instructions: string(value, "reviewGuideInstructions").unwrap_or_default(),
            review_guide_instructions_mixed: bool_or(value, "reviewGuideInstructionsMixed", false),
            review_guide_model_selection: parse_model_selection(
                value.get("reviewGuideModelSelection"),
            ),
            review_guide_model_mixed: bool_or(value, "reviewGuideModelMixed", false),
            source_control_writer_model_selection: parse_model_selection(
                value.get("sourceControlWriterModelSelection"),
            ),
            source_control_writer_model_mixed: bool_or(
                value,
                "sourceControlWriterModelMixed",
                false,
            ),
            text_generation_providers,
            environments,
            pending_keys: BTreeSet::new(),
            toasts: Vec::new(),
        }
    }

    pub fn recorded() -> Self {
        Self::from_fixture(
            &serde_json::from_str(include_str!("fixture.json")).unwrap_or(Value::Null),
        )
    }

    pub fn view_state(&self) -> SourceControlViewState {
        if self.disconnected || self.environment_id.is_none() {
            SourceControlViewState::NoEnvironment
        } else if !self.can_read {
            SourceControlViewState::NoPermission
        } else if self.is_loading {
            SourceControlViewState::Loading
        } else if self.error.is_some() {
            SourceControlViewState::Failed
        } else if self.version_control_systems.is_empty() && self.providers.is_empty() {
            SourceControlViewState::Empty
        } else {
            SourceControlViewState::Ready
        }
    }

    pub fn has_server_targets(&self) -> bool {
        self.connected_environments > 0
    }

    pub fn environment_title(&self, title: &str) -> String {
        if self.aggregate && !self.environment_label.is_empty() {
            format!(
                "{} ÃƒÆ’Ã†â€™Ãƒâ€ Ã¢â‚¬â„¢ÃƒÆ’Ã¢â‚¬Â ÃƒÂ¢Ã¢â€šÂ¬Ã¢â€žÂ¢ÃƒÆ’Ã†â€™Ãƒâ€šÃ‚Â¢ÃƒÆ’Ã‚Â¢ÃƒÂ¢Ã¢â€šÂ¬Ã…Â¡Ãƒâ€šÃ‚Â¬ÃƒÆ’Ã¢â‚¬Â¦Ãƒâ€šÃ‚Â¡ÃƒÆ’Ã†â€™Ãƒâ€ Ã¢â‚¬â„¢ÃƒÆ’Ã‚Â¢ÃƒÂ¢Ã¢â‚¬Å¡Ã‚Â¬Ãƒâ€¦Ã‚Â¡ÃƒÆ’Ã†â€™ÃƒÂ¢Ã¢â€šÂ¬Ã…Â¡ÃƒÆ’Ã¢â‚¬Å¡Ãƒâ€šÃ‚Â· {}",
                title, self.environment_label
            )
        } else {
            title.to_owned()
        }
    }

    pub fn provider(&self, kind: &str) -> Option<&ProviderDiscoveryItem> {
        self.providers.iter().find(|provider| provider.kind == kind)
    }

    pub fn visible_row_range(&self, scroll_top: f32, viewport_height: f32) -> Range<usize> {
        visible_row_range(scroll_top, viewport_height, self.providers.len())
    }

    pub fn is_provider_offered(&self, kind: &str) -> bool {
        self.offered_source_control_providers
            .get(kind)
            .copied()
            .unwrap_or(kind == "github")
    }

    pub fn provider_summary(&self, provider: &ProviderDiscoveryItem) -> String {
        let install_hint = provider.install_hint.clone().unwrap_or_default();
        if !provider.is_available() {
            return copy::NOT_AVAILABLE_ON_SERVER.replace("{hint}", &install_hint);
        }
        match provider.auth.status {
            AuthStatus::Authenticated => match &provider.auth.account {
                Some(account) => {
                    let mut text =
                        copy::AUTHENTICATED_AS.replace("{account}", &redacted_placeholder(account));
                    if let Some(detail) = &provider.auth.detail {
                        text.push_str(" ÃƒÆ’Ã†â€™Ãƒâ€ Ã¢â‚¬â„¢ÃƒÆ’Ã¢â‚¬Â ÃƒÂ¢Ã¢â€šÂ¬Ã¢â€žÂ¢ÃƒÆ’Ã†â€™Ãƒâ€šÃ‚Â¢ÃƒÆ’Ã‚Â¢ÃƒÂ¢Ã¢â€šÂ¬Ã…Â¡Ãƒâ€šÃ‚Â¬ÃƒÆ’Ã¢â‚¬Â¦Ãƒâ€šÃ‚Â¡ÃƒÆ’Ã†â€™Ãƒâ€ Ã¢â‚¬â„¢ÃƒÆ’Ã‚Â¢ÃƒÂ¢Ã¢â‚¬Å¡Ã‚Â¬Ãƒâ€¦Ã‚Â¡ÃƒÆ’Ã†â€™ÃƒÂ¢Ã¢â€šÂ¬Ã…Â¡ÃƒÆ’Ã¢â‚¬Å¡Ãƒâ€šÃ‚Â· ");
                        text.push_str(detail);
                    }
                    text
                }
                None => copy::AUTHENTICATED.to_owned(),
            },
            AuthStatus::Unauthenticated => {
                if provider.executable.is_empty()
                    && !provider
                        .auth
                        .accounts
                        .iter()
                        .any(|entry| entry.authenticated)
                {
                    return copy::AVAILABLE_HINT.replace("{hint}", &install_hint);
                }
                if provider.auth.has_authenticated_accounts() {
                    return provider.auth.detail.clone().unwrap_or_else(|| {
                        copy::EVERY_HOST_TURNED_OFF.replace("{label}", &provider.label)
                    });
                }
                copy::NOT_AUTHENTICATED_ON_SERVER
                    .replace("{label}", &provider.label)
                    .replace("{executable}", &provider.executable)
            }
            AuthStatus::Unknown => copy::COULD_NOT_VERIFY
                .replace("{label}", &provider.label)
                .replace(
                    "{detail}",
                    provider.auth.detail.as_deref().unwrap_or(&install_hint),
                ),
        }
    }

    pub fn vcs_summary(&self, item: &VcsDiscoveryItem) -> String {
        if item.is_coming_soon() {
            return copy::SUPPORT_COMING_SOON.replace("{label}", &item.label);
        }
        if !item.is_available() {
            return copy::NOT_AVAILABLE_ON_SERVER
                .replace("{hint}", item.install_hint.as_deref().unwrap_or_default());
        }
        copy::AVAILABLE.to_owned()
    }

    pub fn perform_command(
        &mut self,
        key: &str,
        command: &SourceControlCommand,
        on_command: &OnCommand,
        on_refresh: &OnRefresh,
    ) -> ActionOutcome {
        if self.pending_keys.contains(key) {
            return ActionOutcome::Interrupted;
        }
        self.pending_keys.insert(key.to_owned());
        let outcome = on_command(command);
        match &outcome {
            ActionOutcome::Success => on_refresh(),
            ActionOutcome::Failure(error) => {
                let title = match command {
                    SourceControlCommand::SetPullRequestRoutingPermission { .. } => {
                        copy::PR_ROUTING_SAVE_FAILED
                    }
                    SourceControlCommand::ScanEnvironment { .. } => {
                        copy::COULD_NOT_SCAN_SERVER_ENVIRONMENT
                    }
                    SourceControlCommand::UpdateSettings { patch, .. } => {
                        if patch.get("sourceControlWriterModelSelection").is_some() {
                            copy::SOURCE_CONTROL_WRITER_MODEL_NOT_SAVED
                        } else if patch.get("reviewGuideModelSelection").is_some() {
                            copy::REVIEW_GUIDE_MODEL_NOT_SAVED
                        } else if patch.get("sourceControlHosts").is_some() {
                            copy::REQUEST_FAILED
                        } else {
                            copy::REQUEST_FAILED
                        }
                    }
                };
                self.toasts.push(
                    ToastData::new(format!("source-control-toast-{}", self.toasts.len()), title)
                        .type_(ToastType::Error)
                        .description(error.clone()),
                );
            }
            ActionOutcome::Interrupted => {}
        }
        self.pending_keys.remove(key);
        outcome
    }

    fn environment_id(&self) -> String {
        self.environment_id.clone().unwrap_or_default()
    }

    fn update_settings(
        &mut self,
        key: &str,
        patch: Value,
        on_command: &OnCommand,
        on_refresh: &OnRefresh,
    ) -> ActionOutcome {
        if !self.can_update_settings {
            return ActionOutcome::Interrupted;
        }
        let command = SourceControlCommand::UpdateSettings {
            environment_id: self.environment_id(),
            patch,
        };
        self.perform_command(key, &command, on_command, on_refresh)
    }

    pub fn scan_environment(
        &mut self,
        on_command: &OnCommand,
        on_refresh: &OnRefresh,
    ) -> ActionOutcome {
        let command = SourceControlCommand::ScanEnvironment {
            environment_id: self.environment_id(),
        };
        self.perform_command("scan", &command, on_command, on_refresh)
    }

    pub fn set_provider_offered(
        &mut self,
        kind: &str,
        checked: bool,
        on_command: &OnCommand,
        on_refresh: &OnRefresh,
    ) -> ActionOutcome {
        if self.is_provider_offered(kind) == checked {
            return ActionOutcome::Interrupted;
        }
        let mut providers_patch = Map::new();
        providers_patch.insert(kind.to_owned(), Value::Bool(checked));
        let mut patch_object = Map::new();
        patch_object.insert(
            "offeredSourceControlProviders".into(),
            Value::Object(providers_patch),
        );
        let patch = Value::Object(patch_object);
        let outcome =
            self.update_settings(&format!("offered:{kind}"), patch, on_command, on_refresh);
        if outcome == ActionOutcome::Success {
            self.offered_source_control_providers
                .insert(kind.to_owned(), checked);
        }
        outcome
    }

    pub fn save_host_choice(
        &mut self,
        kind: &str,
        host: &str,
        enabled: Option<bool>,
        account: Option<Option<String>>,
        on_command: &OnCommand,
        on_refresh: &OnRefresh,
    ) -> ActionOutcome {
        let Some(provider) = self.provider(kind) else {
            return ActionOutcome::Interrupted;
        };
        let next = next_host_account_choices(&provider.host_settings.hosts, host, enabled, account);
        let hosts_json: Map<String, Value> = next
            .iter()
            .map(|(host, choice)| {
                let mut object = Map::new();
                object.insert("enabled".into(), Value::Bool(choice.enabled));
                if let Some(account) = &choice.account {
                    object.insert("account".into(), Value::String(account.clone()));
                }
                (host.clone(), Value::Object(object))
            })
            .collect();
        let mut nested = Map::new();
        nested.insert("hosts".into(), Value::Object(hosts_json));
        let mut hosts_patch = Map::new();
        hosts_patch.insert(kind.to_owned(), Value::Object(nested));
        let mut patch_object = Map::new();
        patch_object.insert("sourceControlHosts".into(), Value::Object(hosts_patch));
        let patch = Value::Object(patch_object);
        let outcome = self.update_settings(
            &format!("host:{kind}:{host}"),
            patch,
            on_command,
            on_refresh,
        );
        if outcome == ActionOutcome::Success {
            if let Some(provider) = self.providers.iter_mut().find(|item| item.kind == kind) {
                provider.host_settings.hosts = next;
            }
        }
        outcome
    }

    pub fn save_token(
        &mut self,
        kind: &str,
        host: &str,
        token: &str,
        on_command: &OnCommand,
        on_refresh: &OnRefresh,
    ) -> ActionOutcome {
        let target = host.trim().to_lowercase();
        if target.is_empty() {
            return ActionOutcome::Interrupted;
        }
        let Some(provider) = self.provider(kind) else {
            return ActionOutcome::Interrupted;
        };
        let mut tokens = provider.host_settings.tokens.clone();
        let submission = token.trim();
        if submission.is_empty() {
            tokens.remove(&target);
        } else {
            tokens.insert(target.clone(), SecretValue::Text(submission.to_owned()));
        }
        let tokens_json: Map<String, Value> = tokens
            .iter()
            .map(|(host, token)| (host.clone(), token.to_json()))
            .collect();
        let mut nested = Map::new();
        nested.insert("tokens".into(), Value::Object(tokens_json));
        let mut hosts_patch = Map::new();
        hosts_patch.insert(kind.to_owned(), Value::Object(nested));
        let mut patch_object = Map::new();
        patch_object.insert("sourceControlHosts".into(), Value::Object(hosts_patch));
        let patch = Value::Object(patch_object);
        let outcome = self.update_settings(
            &format!("token:{kind}:{target}"),
            patch,
            on_command,
            on_refresh,
        );
        if outcome == ActionOutcome::Success {
            if let Some(provider) = self.providers.iter_mut().find(|item| item.kind == kind) {
                provider.host_settings.tokens = tokens;
            }
        }
        outcome
    }

    pub fn saved_hosts(&self, kind: &str) -> Vec<String> {
        self.provider(kind)
            .map(|provider| {
                provider
                    .host_settings
                    .tokens
                    .iter()
                    .filter(|(_, token)| has_token(Some(token)))
                    .map(|(host, _)| host.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    pub fn host_token(&self, kind: &str, host: &str) -> Option<SecretValue> {
        self.provider(kind)
            .and_then(|provider| provider.host_settings.tokens.get(host).cloned())
    }

    pub fn set_writing_mode(
        &mut self,
        mode: WritingStyleMode,
        on_command: &OnCommand,
        on_refresh: &OnRefresh,
    ) -> ActionOutcome {
        let patch = json!({ "sourceControlWritingStyle": { "mode": mode.as_str() } });
        let outcome = self.update_settings("writing:mode", patch, on_command, on_refresh);
        if outcome == ActionOutcome::Success {
            self.writing_style.mode = mode;
            self.writing_mixed.mode = false;
        }
        outcome
    }

    pub fn set_custom_instructions(
        &mut self,
        instructions: &str,
        on_command: &OnCommand,
        on_refresh: &OnRefresh,
    ) -> ActionOutcome {
        let trimmed = instructions.trim().to_owned();
        if trimmed == self.writing_style.custom_instructions
            && !self.writing_mixed.custom_instructions
        {
            return ActionOutcome::Success;
        }
        let patch = json!({ "sourceControlWritingStyle": { "customInstructions": trimmed } });
        let outcome = self.update_settings("writing:instructions", patch, on_command, on_refresh);
        if outcome == ActionOutcome::Success {
            self.writing_style.custom_instructions = trimmed;
            self.writing_mixed.custom_instructions = false;
        }
        outcome
    }

    pub fn apply_instructions_to_all(
        &mut self,
        instructions: &str,
        on_command: &OnCommand,
        on_refresh: &OnRefresh,
    ) -> ActionOutcome {
        let trimmed = instructions.trim().to_owned();
        let patch = json!({
            "sourceControlWritingStyle": { "mode": "custom", "customInstructions": trimmed }
        });
        let outcome =
            self.update_settings("writing:all-instructions", patch, on_command, on_refresh);
        if outcome == ActionOutcome::Success {
            self.writing_style.mode = WritingStyleMode::Custom;
            self.writing_style.custom_instructions = trimmed;
            self.writing_mixed = WritingMixed {
                mode: false,
                custom_instructions: false,
                follow_change_request_templates: self.writing_mixed.follow_change_request_templates,
            };
        }
        outcome
    }

    pub fn reset_writing_style(
        &mut self,
        on_command: &OnCommand,
        on_refresh: &OnRefresh,
    ) -> ActionOutcome {
        let defaults = WritingStyleSettings::default();
        let patch = json!({
            "sourceControlWritingStyle": {
                "mode": defaults.mode.as_str(),
                "customInstructions": defaults.custom_instructions,
            }
        });
        let outcome = self.update_settings("writing:reset", patch, on_command, on_refresh);
        if outcome == ActionOutcome::Success {
            self.writing_style.mode = defaults.mode;
            self.writing_style.custom_instructions = defaults.custom_instructions;
            self.writing_mixed.mode = false;
            self.writing_mixed.custom_instructions = false;
        }
        outcome
    }

    pub fn set_follow_templates(
        &mut self,
        checked: bool,
        on_command: &OnCommand,
        on_refresh: &OnRefresh,
    ) -> ActionOutcome {
        let patch = json!({
            "sourceControlWritingStyle": { "followChangeRequestTemplates": checked }
        });
        let outcome = self.update_settings("writing:templates", patch, on_command, on_refresh);
        if outcome == ActionOutcome::Success {
            self.writing_style.follow_change_request_templates = checked;
            self.writing_mixed.follow_change_request_templates = false;
        }
        outcome
    }

    pub fn reset_follow_templates(
        &mut self,
        on_command: &OnCommand,
        on_refresh: &OnRefresh,
    ) -> ActionOutcome {
        let defaults = WritingStyleSettings::default();
        let patch = json!({
            "sourceControlWritingStyle": {
                "followChangeRequestTemplates": defaults.follow_change_request_templates
            }
        });
        let outcome =
            self.update_settings("writing:reset-templates", patch, on_command, on_refresh);
        if outcome == ActionOutcome::Success {
            self.writing_style.follow_change_request_templates =
                defaults.follow_change_request_templates;
            self.writing_mixed.follow_change_request_templates = false;
        }
        outcome
    }

    pub fn set_review_guides_enabled(
        &mut self,
        enabled: bool,
        on_command: &OnCommand,
        on_refresh: &OnRefresh,
    ) -> ActionOutcome {
        let patch = json!({ "reviewGuidesEnabled": enabled });
        let outcome = self.update_settings("review-guides:enabled", patch, on_command, on_refresh);
        if outcome == ActionOutcome::Success {
            self.review_guides_enabled = enabled;
        }
        outcome
    }

    pub fn set_review_guide_instructions(
        &mut self,
        instructions: &str,
        on_command: &OnCommand,
        on_refresh: &OnRefresh,
    ) -> ActionOutcome {
        let trimmed = instructions.trim().to_owned();
        if trimmed == self.review_guide_instructions && !self.review_guide_instructions_mixed {
            return ActionOutcome::Success;
        }
        let patch = json!({ "reviewGuideInstructions": trimmed });
        let outcome =
            self.update_settings("review-guides:instructions", patch, on_command, on_refresh);
        if outcome == ActionOutcome::Success {
            self.review_guide_instructions = trimmed;
            self.review_guide_instructions_mixed = false;
        }
        outcome
    }

    pub fn reset_review_guide_instructions(
        &mut self,
        on_command: &OnCommand,
        on_refresh: &OnRefresh,
    ) -> ActionOutcome {
        let patch = json!({ "reviewGuideInstructions": "" });
        let outcome = self.update_settings(
            "review-guides:reset-instructions",
            patch,
            on_command,
            on_refresh,
        );
        if outcome == ActionOutcome::Success {
            self.review_guide_instructions.clear();
            self.review_guide_instructions_mixed = false;
        }
        outcome
    }

    fn default_model(&self) -> Option<ModelSelection> {
        self.text_generation_providers
            .first()
            .map(|provider| ModelSelection {
                instance_id: provider.instance_id.clone(),
                model: provider.default_model.clone(),
            })
    }

    fn next_model(
        current: &ModelSelection,
        providers: &[TextGenerationProvider],
    ) -> ModelSelection {
        let mut choices = Vec::new();
        for provider in providers {
            for model in &provider.models {
                choices.push(ModelSelection {
                    instance_id: provider.instance_id.clone(),
                    model: model.clone(),
                });
            }
        }
        if choices.is_empty() {
            return current.clone();
        }
        let index = choices
            .iter()
            .position(|choice| choice == current)
            .map(|index| (index + 1) % choices.len())
            .unwrap_or(0);
        choices[index].clone()
    }

    pub fn cycle_source_control_writer_model(
        &mut self,
        on_command: &OnCommand,
        on_refresh: &OnRefresh,
    ) -> ActionOutcome {
        let next = match &self.source_control_writer_model_selection {
            Some(current) => Self::next_model(current, &self.text_generation_providers),
            None => {
                let Some(default) = self.default_model() else {
                    return ActionOutcome::Interrupted;
                };
                default
            }
        };
        self.set_source_control_writer_model(Some(next), on_command, on_refresh)
    }

    pub fn set_source_control_writer_model(
        &mut self,
        selection: Option<ModelSelection>,
        on_command: &OnCommand,
        on_refresh: &OnRefresh,
    ) -> ActionOutcome {
        let patch = json!({ "sourceControlWriterModelSelection": model_selection_json(selection.as_ref()) });
        let outcome = self.update_settings("writing:writer-model", patch, on_command, on_refresh);
        if outcome == ActionOutcome::Success {
            self.source_control_writer_model_selection = selection;
            self.source_control_writer_model_mixed = false;
        }
        outcome
    }

    pub fn toggle_source_control_writer_model(
        &mut self,
        enabled: bool,
        on_command: &OnCommand,
        on_refresh: &OnRefresh,
    ) -> ActionOutcome {
        if enabled {
            let Some(default) = self.default_model() else {
                return ActionOutcome::Interrupted;
            };
            self.set_source_control_writer_model(Some(default), on_command, on_refresh)
        } else {
            self.set_source_control_writer_model(None, on_command, on_refresh)
        }
    }

    pub fn cycle_review_guide_model(
        &mut self,
        on_command: &OnCommand,
        on_refresh: &OnRefresh,
    ) -> ActionOutcome {
        let next = match &self.review_guide_model_selection {
            Some(current) => Self::next_model(current, &self.text_generation_providers),
            None => {
                let Some(default) = self.default_model() else {
                    return ActionOutcome::Interrupted;
                };
                default
            }
        };
        self.set_review_guide_model(Some(next), on_command, on_refresh)
    }

    pub fn set_review_guide_model(
        &mut self,
        selection: Option<ModelSelection>,
        on_command: &OnCommand,
        on_refresh: &OnRefresh,
    ) -> ActionOutcome {
        let patch =
            json!({ "reviewGuideModelSelection": model_selection_json(selection.as_ref()) });
        let outcome = self.update_settings("review-guides:model", patch, on_command, on_refresh);
        if outcome == ActionOutcome::Success {
            self.review_guide_model_selection = selection;
            self.review_guide_model_mixed = false;
        }
        outcome
    }

    pub fn toggle_review_guide_model(
        &mut self,
        enabled: bool,
        on_command: &OnCommand,
        on_refresh: &OnRefresh,
    ) -> ActionOutcome {
        if enabled {
            let Some(default) = self.default_model() else {
                return ActionOutcome::Interrupted;
            };
            self.set_review_guide_model(Some(default), on_command, on_refresh)
        } else {
            self.set_review_guide_model(None, on_command, on_refresh)
        }
    }

    pub fn pull_request_routing_summary(&self) -> Option<String> {
        let groups: Vec<String> = [
            PullRequestPermission::ReadWrite,
            PullRequestPermission::Read,
        ]
        .into_iter()
        .filter_map(|permission| {
            let labels: Vec<&str> = self
                .environments
                .iter()
                .filter(|environment| environment.permission == permission)
                .map(|environment| environment.label.as_str())
                .collect();
            if labels.is_empty() {
                None
            } else {
                let template = if permission == PullRequestPermission::ReadWrite {
                    copy::PR_ROUTING_SUMMARY_READ_WRITE
                } else {
                    copy::PR_ROUTING_SUMMARY_READ
                };
                Some(template.replace("{machines}", &labels.join(", ")))
            }
        })
        .collect();
        if groups.is_empty() {
            None
        } else {
            Some(groups.join(" ÃƒÆ’Ã†â€™Ãƒâ€ Ã¢â‚¬â„¢ÃƒÆ’Ã¢â‚¬Â ÃƒÂ¢Ã¢â€šÂ¬Ã¢â€žÂ¢ÃƒÆ’Ã†â€™Ãƒâ€šÃ‚Â¢ÃƒÆ’Ã‚Â¢ÃƒÂ¢Ã¢â€šÂ¬Ã…Â¡Ãƒâ€šÃ‚Â¬ÃƒÆ’Ã¢â‚¬Â¦Ãƒâ€šÃ‚Â¡ÃƒÆ’Ã†â€™Ãƒâ€ Ã¢â‚¬â„¢ÃƒÆ’Ã‚Â¢ÃƒÂ¢Ã¢â‚¬Å¡Ã‚Â¬Ãƒâ€¦Ã‚Â¡ÃƒÆ’Ã†â€™ÃƒÂ¢Ã¢â€šÂ¬Ã…Â¡ÃƒÆ’Ã¢â‚¬Å¡Ãƒâ€šÃ‚Â· "))
        }
    }

    pub fn cycle_pull_request_routing_permission(
        &mut self,
        environment_id: &str,
        on_command: &OnCommand,
        on_refresh: &OnRefresh,
    ) -> ActionOutcome {
        let Some(environment) = self
            .environments
            .iter()
            .find(|environment| environment.environment_id == environment_id)
        else {
            return ActionOutcome::Interrupted;
        };
        if !environment.connected || !self.can_update_settings {
            return ActionOutcome::Interrupted;
        }
        let next = environment.permission.next();
        let command = SourceControlCommand::SetPullRequestRoutingPermission {
            environment_id: environment_id.to_owned(),
            permission: next,
        };
        let outcome = self.perform_command(
            &format!("routing:{environment_id}"),
            &command,
            on_command,
            on_refresh,
        );
        if outcome == ActionOutcome::Success {
            if let Some(environment) = self
                .environments
                .iter_mut()
                .find(|environment| environment.environment_id == environment_id)
            {
                environment.permission = next;
            }
        }
        outcome
    }

    pub fn visible_providers(
        &self,
        scroll_top: f32,
        viewport_height: f32,
    ) -> Vec<(usize, &ProviderDiscoveryItem)> {
        let range = self.visible_row_range(scroll_top, viewport_height);
        self.providers
            .iter()
            .enumerate()
            .filter(|(index, _)| range.contains(index))
            .collect()
    }
}

pub fn visible_row_range(scroll_top: f32, viewport_height: f32, total_rows: usize) -> Range<usize> {
    if total_rows == 0 {
        return 0..0;
    }
    let scroll_top = scroll_top.max(0.0);
    let start = (scroll_top / ESTIMATED_PROVIDER_ROW_PX).floor() as usize;
    let visible = ((viewport_height + 2.0 * PROVIDER_OVERSCAN_PX) / ESTIMATED_PROVIDER_ROW_PX)
        .ceil() as usize;
    let start = start.min(total_rows);
    let end = (start + visible + 1).min(total_rows);
    start..end
}

pub fn scroll_after(current: f32, delta: f32, content_rows: usize) -> f32 {
    let max = (content_rows as f32 * ESTIMATED_PROVIDER_ROW_PX).max(0.0);
    (current + delta).clamp(0.0, max)
}

struct ProviderInputs {
    host: Entity<gpui_kit::component::input::InputState>,
    token: Entity<gpui_kit::component::input::InputState>,
}

struct ScreenInputs {
    providers: Vec<ProviderInputs>,
    custom_instructions: Entity<gpui_kit::component::input::TextareaState>,
    all_instructions: Entity<gpui_kit::component::input::TextareaState>,
    review_guide_instructions: Entity<gpui_kit::component::input::TextareaState>,
}

pub struct SourceControlScreen {
    theme: Theme,
    model: SourceControlModel,
    on_command: OnCommand,
    on_refresh: OnRefresh,
    scroll_top: f32,
    viewport_height: f32,
    expanded: BTreeSet<String>,
    revealed: BTreeSet<String>,
    show_all_instructions: bool,
    inputs: ScreenInputs,
}

impl SourceControlScreen {
    pub fn new(
        theme: Theme,
        model: SourceControlModel,
        on_command: OnCommand,
        on_refresh: OnRefresh,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let providers = model
            .providers
            .iter()
            .map(|provider| {
                let default_host = provider.credentials.public_host.clone().unwrap_or_default();
                let host = cx.new(|cx| {
                    gpui_kit::component::input::InputState::new(window, cx)
                        .placeholder(default_host.clone())
                });
                let token = cx.new(|cx| {
                    gpui_kit::component::input::InputState::new(window, cx).placeholder("")
                });
                ProviderInputs { host, token }
            })
            .collect();
        let custom_instructions = cx.new(|cx| {
            gpui_kit::component::input::TextareaState::new(window, cx)
                .placeholder(copy::CUSTOM_INSTRUCTIONS_PLACEHOLDER)
        });
        let all_instructions = cx.new(|cx| {
            gpui_kit::component::input::TextareaState::new(window, cx)
                .placeholder(copy::WRITE_INSTRUCTIONS_FOR_SELECTED)
        });
        let review_guide_instructions = cx.new(|cx| {
            gpui_kit::component::input::TextareaState::new(window, cx)
                .placeholder(copy::REVIEW_GUIDE_INSTRUCTIONS_PLACEHOLDER)
        });
        Self {
            theme,
            model,
            on_command,
            on_refresh,
            scroll_top: 0.0,
            viewport_height: 720.0,
            expanded: BTreeSet::new(),
            revealed: BTreeSet::new(),
            show_all_instructions: false,
            inputs: ScreenInputs {
                providers,
                custom_instructions,
                all_instructions,
                review_guide_instructions,
            },
        }
    }

    pub fn model(&self) -> &SourceControlModel {
        &self.model
    }

    pub fn scroll_to(&mut self, scroll_top: f32) {
        self.scroll_top = scroll_top.max(0.0);
    }

    pub fn scroll_by(&mut self, delta: f32) {
        self.scroll_top = scroll_after(
            self.scroll_top,
            delta,
            self.model.version_control_systems.len() + self.model.providers.len(),
        );
    }

    fn display_account(&self, key: &str, account: &str) -> String {
        if self.revealed.contains(key) {
            account.to_owned()
        } else {
            redacted_placeholder(account)
        }
    }

    fn provider_row(
        &self,
        index: usize,
        provider: &ProviderDiscoveryItem,
        section: SettingsSection,
        cx: &mut Context<Self>,
    ) -> SettingsSection {
        let kind = provider.kind.clone();
        let expanded_key = format!("provider:{}", kind);
        let is_expanded = self.expanded.contains(&expanded_key);
        let mut controls = div().flex().items_center().gap_2();
        controls = controls.child(
            IconButton::new(
                format!("provider-toggle-{kind}"),
                if is_expanded {
                    IconName::ChevronUp
                } else {
                    IconName::ChevronDown
                },
            )
            .label(copy::TOGGLE_PROVIDER_DETAILS.replace("{label}", &provider.label))
            .variant(ButtonVariant::GhostMuted)
            .size(ButtonSize::IconXs)
            .on_click(cx.listener(
                move |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                    if !this.expanded.remove(&expanded_key) {
                        this.expanded.insert(expanded_key.clone());
                    }
                    cx.notify();
                },
            )),
        );
        let kind_for_offered = kind.clone();
        let label_for_offered = provider.label.clone();
        controls = controls.child(
            Switch::new(format!("provider-offered-{kind}"))
                .checked(self.model.is_provider_offered(&kind))
                .disabled(!self.model.can_update_settings)
                .aria_label(copy::OFFER_PROVIDER_LABEL.replace("{label}", &label_for_offered))
                .on_change(cx.listener(move |this: &mut Self, checked: &bool, _, cx| {
                    let checked = *checked;
                    let _ = this.model.set_provider_offered(
                        &kind_for_offered,
                        checked,
                        &this.on_command.clone(),
                        &this.on_refresh.clone(),
                    );
                    cx.notify();
                })),
        );
        if provider.auth.status == AuthStatus::Unauthenticated {
            controls = controls.child(
                Badge::new(format!("provider-auth-badge-{kind}"), provider.auth.label())
                    .variant(BadgeVariant::Secondary)
                    .size(BadgeSize::Sm),
            );
        }
        let mut row = SettingsRow::new(format!("provider-{kind}"), provider.label.clone())
            .description(self.model.provider_summary(provider))
            .control(controls);
        if let Some(version) = &provider.version {
            row = row.status(version.clone());
        }
        let mut section = section.child(row);
        if is_expanded {
            section = section.child(self.provider_details(index, provider, cx));
        }
        section
    }

    fn provider_details(
        &self,
        index: usize,
        provider: &ProviderDiscoveryItem,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let kind = provider.kind.clone();
        let credentials = provider.credentials.clone();
        let mut details = div().flex().flex_col().gap_4().px_4().pb_4();
        if provider.app_sign_in {
            details = details.child(
                div()
                    .text_xs()
                    .text_color(self.theme.colors.muted_foreground)
                    .child(copy::OR_USE_OWN_CREDENTIALS),
            );
        }
        let token_access = credentials.token_access_label(&kind);
        details = details.child(
            div()
                .text_xs()
                .text_color(self.theme.colors.muted_foreground)
                .child(
                    copy::TOKEN_USED_BEFORE
                        .replace("{env}", &credentials.token_env_var)
                        .replace("{cli}", &credentials.cli_name)
                        .replace("{label}", &provider.label)
                        .replace("{cliLabel}", &credentials.cli_label)
                        .replace("{tokenAccess}", &token_access),
                ),
        );
        if let Some(inputs) = self.inputs.providers.get(index) {
            let mut form = div().flex().items_center().gap_2();
            form = form.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_xs().child(copy::HOST))
                    .child(
                        InputField::new(format!("token-host-{kind}"), inputs.host.clone())
                            .size(InputSize::Sm)
                            .aria_label(copy::HOST),
                    ),
            );
            form = form.child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .child(div().text_xs().child(copy::TOKEN))
                    .child(
                        InputField::new(format!("token-value-{kind}"), inputs.token.clone())
                            .size(InputSize::Sm)
                            .aria_label(copy::HOST_TOKEN.replace("{host}", &provider.label)),
                    ),
            );
            let default_host = credentials.public_host.clone().unwrap_or_default();
            let default_host_for_save = default_host.clone();
            let host_state = inputs.host.clone();
            let token_state = inputs.token.clone();
            let kind_for_save = kind.clone();
            form = form.child(
                Button::new(format!("token-save-{kind}"))
                    .label(copy::SAVE)
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Xs)
                    .disabled(!self.model.can_update_settings)
                    .on_click(cx.listener(
                        move |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                            let typed_host = host_state.read(cx).value().to_string();
                            let host = if typed_host.trim().is_empty() {
                                default_host_for_save.clone()
                            } else {
                                typed_host
                            };
                            let token = token_state.read(cx).value().to_string();
                            let _ = this.model.save_token(
                                &kind_for_save,
                                &host,
                                &token,
                                &this.on_command.clone(),
                                &this.on_refresh.clone(),
                            );
                            cx.notify();
                        },
                    )),
            );
            let remove_host = default_host.clone();
            let kind_for_remove = kind.clone();
            form = form.child(
                Button::new(format!("token-remove-{kind}"))
                    .label(copy::REMOVE)
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Xs)
                    .disabled(!self.model.can_update_settings)
                    .on_click(cx.listener(
                        move |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                            let _ = this.model.save_token(
                                &kind_for_remove,
                                &remove_host,
                                "",
                                &this.on_command.clone(),
                                &this.on_refresh.clone(),
                            );
                            cx.notify();
                        },
                    )),
            );
            details = details.child(form);
        }
        let saved = self.model.saved_hosts(&kind);
        let saved_text = if saved.is_empty() {
            copy::NO_TOKEN_SAVED
                .replace("{env}", &credentials.token_env_var)
                .replace("{cli}", &credentials.cli_name)
        } else {
            copy::SAVED_FOR_HOSTS.replace("{hosts}", &saved.join(", "))
        };
        details = details.child(
            div()
                .text_xs()
                .text_color(self.theme.colors.muted_foreground)
                .child(saved_text),
        );

        if provider.is_available() {
            details = details.child(self.account_settings(provider, cx));
        }
        details.into_any_element()
    }

    fn account_settings(
        &self,
        provider: &ProviderDiscoveryItem,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let kind = provider.kind.clone();
        let groups = group_host_accounts(&provider.auth.accounts);
        if groups.is_empty() {
            let message =
                copy::SIGN_IN_WITH.replace("{command}", &provider.credentials.login_command);
            return div()
                .text_xs()
                .text_color(self.theme.colors.muted_foreground)
                .child(message)
                .into_any_element();
        }
        let head_key = format!("accounts:{kind}");
        let revealed = self.revealed.contains(&head_key);
        let reveal_label = if revealed {
            copy::HIDE_ACCOUNTS.replace("{label}", &provider.label)
        } else {
            copy::REVEAL_ACCOUNTS.replace("{label}", &provider.label)
        };
        let mut accounts = div().flex().flex_col().gap_3();
        let head_key_for_button = head_key.clone();
        accounts = accounts.child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap_3()
                .child(
                    div()
                        .text_xs()
                        .text_color(self.theme.colors.muted_foreground)
                        .child(
                            copy::CHOOSE_CLI_LOGIN
                                .replace("{cli}", &provider.credentials.cli_name)
                                .replace("{label}", &provider.label),
                        ),
                )
                .child(
                    Button::new(format!("accounts-reveal-{kind}"))
                        .label(reveal_label)
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Xs)
                        .on_click(cx.listener(
                            move |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                                if !this.revealed.remove(&head_key_for_button) {
                                    this.revealed.insert(head_key_for_button.clone());
                                }
                                cx.notify();
                            },
                        )),
                ),
        );
        for group in groups {
            let host = group.host.clone();
            let choice = provider
                .host_settings
                .hosts
                .get(&host)
                .cloned()
                .unwrap_or(HostChoice {
                    enabled: true,
                    account: None,
                });
            let stale_pin = choice
                .account
                .as_ref()
                .is_some_and(|account| !group.selectable.contains(account));
            let pinned = choice
                .account
                .clone()
                .filter(|_| !stale_pin)
                .unwrap_or_else(|| "active cli account".into());
            let reveal_key = head_key.clone();
            let mut block = div().flex().flex_col().gap_2();
            let mut header = div().flex().items_center().justify_between().gap_3();
            let mut host_info = div().flex().flex_col().gap_1().child(
                div()
                    .text_xs()
                    .font_weight(FontWeight::MEDIUM)
                    .child(host.clone()),
            );
            if group.selectable.len() == 1 {
                host_info = host_info.child(
                    div()
                        .text_xs()
                        .text_color(self.theme.colors.muted_foreground)
                        .child(format!(
                            "{} {}",
                            copy::SIGNED_IN_AS,
                            self.display_account(&reveal_key, &group.selectable[0])
                        )),
                );
            }
            header = header.child(host_info);
            let kind_for_switch = kind.clone();
            let host_for_switch = host.clone();
            header = header.child(
                Switch::new(format!("host-enabled-{kind}-{host}"))
                    .checked(choice.enabled)
                    .aria_label(
                        copy::USE_LABEL_ON_HOST
                            .replace("{label}", &provider.label)
                            .replace("{host}", &host),
                    )
                    .on_change(cx.listener(move |this: &mut Self, checked: &bool, _, cx| {
                        let checked = *checked;
                        let _ = this.model.save_host_choice(
                            &kind_for_switch,
                            &host_for_switch,
                            Some(checked),
                            None,
                            &this.on_command.clone(),
                            &this.on_refresh.clone(),
                        );
                        cx.notify();
                    })),
            );
            block = block.child(header);
            if group.selectable.len() > 1 {
                let active_label = group
                    .active_account
                    .as_ref()
                    .map(|account| {
                        copy::ACTIVE_ACCOUNT_WITH_LOGIN
                            .replace("{cli}", &provider.credentials.cli_name)
                            .replace("{account}", &self.display_account(&reveal_key, account))
                    })
                    .unwrap_or_else(|| {
                        copy::ACTIVE_ACCOUNT_LABEL.replace("{cli}", &provider.credentials.cli_name)
                    });
                let current_label = if pinned == "active cli account" {
                    active_label
                } else {
                    self.display_account(&reveal_key, &pinned)
                };
                let mut next = pinned.clone();
                if let Some(index) = group
                    .selectable
                    .iter()
                    .position(|account| account == &pinned)
                {
                    next = if index + 1 < group.selectable.len() {
                        group.selectable[index + 1].clone()
                    } else {
                        "active cli account".into()
                    };
                } else if let Some(first) = group.selectable.first() {
                    next = first.clone();
                }
                let kind_for_account = kind.clone();
                let host_for_account = host.clone();
                block = block.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div()
                                .text_xs()
                                .text_color(self.theme.colors.muted_foreground)
                                .child(copy::ACCOUNT),
                        )
                        .child(
                            Button::new(format!("host-account-{kind}-{host}"))
                                .label(current_label)
                                .variant(ButtonVariant::Outline)
                                .size(ButtonSize::Xs)
                                .disabled(!choice.enabled)
                                .aria_label(
                                    copy::ACCOUNT_FOR_HOST
                                        .replace("{label}", &provider.label)
                                        .replace("{host}", &host),
                                )
                                .on_click(cx.listener(
                                    move |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                                        let selected = if next == "active cli account" {
                                            None
                                        } else {
                                            Some(next.clone())
                                        };
                                        let _ = this.model.save_host_choice(
                                            &kind_for_account,
                                            &host_for_account,
                                            None,
                                            Some(selected),
                                            &this.on_command.clone(),
                                            &this.on_refresh.clone(),
                                        );
                                        cx.notify();
                                    },
                                )),
                        ),
                );
            }
            if stale_pin {
                let kind_for_active = kind.clone();
                let host_for_active = host.clone();
                block = block.child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap_3()
                        .child(
                            div().text_xs().text_color(self.theme.colors.warning).child(
                                copy::CHOSEN_LOGIN_NOT_SIGNED_IN
                                    .replace("{cli}", &provider.credentials.cli_name),
                            ),
                        )
                        .child(
                            Button::new(format!("host-use-active-{kind}-{host}"))
                                .label(copy::USE_ACTIVE_LOGIN)
                                .variant(ButtonVariant::Outline)
                                .size(ButtonSize::Xs)
                                .on_click(cx.listener(
                                    move |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                                        let _ = this.model.save_host_choice(
                                            &kind_for_active,
                                            &host_for_active,
                                            None,
                                            Some(None),
                                            &this.on_command.clone(),
                                            &this.on_refresh.clone(),
                                        );
                                        cx.notify();
                                    },
                                )),
                        ),
                );
            }
            for entry in &group.broken {
                let reason = entry.error.clone().unwrap_or_else(|| {
                    copy::CLI_REPORTS_INVALID_LOGIN.replace("{cli}", &provider.credentials.cli_name)
                });
                block = block.child(
                    div()
                        .text_xs()
                        .text_color(self.theme.colors.muted_foreground)
                        .child(
                            copy::CANNOT_BE_USED
                                .replace(
                                    "{account}",
                                    &self.display_account(&reveal_key, &entry.account),
                                )
                                .replace("{reason}", &reason),
                        ),
                );
            }
            if let Some(variable) = &group.environment_variable {
                block = block.child(
                    div()
                        .text_xs()
                        .text_color(self.theme.colors.warning)
                        .child(copy::ENVIRONMENT_OVERRIDES.replace("{env}", variable)),
                );
            }
            accounts = accounts.child(block);
        }
        accounts.into_any_element()
    }

    fn writing_section(&self, cx: &mut Context<Self>) -> SettingsSection {
        let style = self.model.writing_style.clone();
        let mixed = self.model.writing_mixed.clone();
        let has_targets = self.model.has_server_targets();
        let mut section =
            SettingsSection::new("source-control-writing", copy::COMMITS_AND_PULL_REQUESTS)
                .icon(IconName::Settings);
        let mode_label = if mixed.mode {
            copy::MIXED.to_owned()
        } else {
            style.mode.label().to_owned()
        };
        let next_mode = style.mode.next();
        let mut mode_row =
            SettingsRow::new(copy::SEARCH_WRITING_STYLE, copy::COMMIT_AND_PR_WRITING)
                .description(if mixed.mode {
                    copy::MIXED.to_owned()
                } else {
                    style.mode.description().to_owned()
                })
                .control(
                    Button::new("writing-mode")
                        .label(mode_label)
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Sm)
                        .disabled(!self.model.can_update_settings)
                        .aria_label(copy::COMMIT_AND_PR_WRITING)
                        .on_click(cx.listener(
                            move |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                                let _ = this.model.set_writing_mode(
                                    next_mode,
                                    &this.on_command.clone(),
                                    &this.on_refresh.clone(),
                                );
                                cx.notify();
                            },
                        )),
                );
        let dirty = mixed.writing_style_mixed()
            || style.mode != WritingStyleSettings::default().mode
            || style.custom_instructions != WritingStyleSettings::default().custom_instructions;
        if dirty {
            mode_row = mode_row.reset_action(
                crate::ui::SettingResetButton::new("writing-reset", copy::RESET_WRITING).on_click(
                    cx.listener(|this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                        let _ = this.model.reset_writing_style(
                            &this.on_command.clone(),
                            &this.on_refresh.clone(),
                        );
                        cx.notify();
                    }),
                ),
            );
        }
        section = section.child(mode_row);

        if mixed.writing_style_mixed() {
            let mut block = div().flex().flex_col().gap_2().px_4().pb_3();
            if self.show_all_instructions {
                block = block.child(
                    TextareaField::new(
                        "writing-all-instructions-input",
                        self.inputs.all_instructions.clone(),
                    )
                    .height(px(96.))
                    .aria_label(copy::CUSTOM_INSTRUCTIONS_FOR_ALL),
                );
                block = block.child(
                    Button::new("writing-apply-all")
                        .label(copy::APPLY_INSTRUCTIONS_TO_ALL)
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Sm)
                        .on_click(cx.listener(
                            |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                                let instructions =
                                    this.inputs.all_instructions.read(cx).value().to_string();
                                let _ = this.model.apply_instructions_to_all(
                                    &instructions,
                                    &this.on_command.clone(),
                                    &this.on_refresh.clone(),
                                );
                                this.show_all_instructions = false;
                                cx.notify();
                            },
                        )),
                );
            } else {
                block = block.child(
                    Button::new("writing-write-all")
                        .label(copy::WRITE_CUSTOM_INSTRUCTIONS_FOR_ALL)
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Sm)
                        .on_click(cx.listener(
                            |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                                this.show_all_instructions = true;
                                cx.notify();
                            },
                        )),
                );
            }
            section = section.child(block);
        } else if style.mode == WritingStyleMode::Custom {
            let input = self.inputs.custom_instructions.clone();
            let mut block = div().flex().flex_col().gap_2().px_4().pb_3();
            block = block.child(
                TextareaField::new("writing-custom-instructions-input", input)
                    .height(px(96.))
                    .aria_label(copy::CUSTOM_COMMIT_AND_PR_INSTRUCTIONS),
            );
            block = block.child(
                Button::new("writing-save-instructions")
                    .label(copy::SAVE)
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Xs)
                    .on_click(cx.listener(
                        |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                            let instructions =
                                this.inputs.custom_instructions.read(cx).value().to_string();
                            let _ = this.model.set_custom_instructions(
                                &instructions,
                                &this.on_command.clone(),
                                &this.on_refresh.clone(),
                            );
                            cx.notify();
                        },
                    )),
            );
            section = section.child(block);
        }

        let guides_row = SettingsRow::new(copy::SEARCH_REVIEW_GUIDES, copy::REVIEW_GUIDES)
            .description(copy::REVIEW_GUIDES_DESCRIPTION)
            .control(
                Switch::new("review-guides-enabled")
                    .checked(self.model.review_guides_enabled)
                    .disabled(!self.model.can_update_settings)
                    .aria_label(copy::REVIEW_GUIDES)
                    .on_change(cx.listener(|this: &mut Self, checked: &bool, _, cx| {
                        let checked = *checked;
                        let _ = this.model.set_review_guides_enabled(
                            checked,
                            &this.on_command.clone(),
                            &this.on_refresh.clone(),
                        );
                        cx.notify();
                    })),
            );
        section = section.child(guides_row);

        if self.model.review_guides_enabled {
            let model_label = if self.model.review_guide_model_mixed {
                copy::MIXED.to_owned()
            } else {
                self.model
                    .review_guide_model_selection
                    .as_ref()
                    .map(ModelSelection::label)
                    .unwrap_or_else(|| String::new())
            };
            let model_row =
                SettingsRow::new(copy::SEARCH_REVIEW_GUIDE_MODEL, copy::REVIEW_GUIDE_MODEL)
                    .description(copy::REVIEW_GUIDE_MODEL_DESCRIPTION)
                    .control(if !has_targets {
                        div()
                            .text_sm()
                            .text_color(self.theme.colors.muted_foreground)
                            .child(copy::CONNECT_ENV_REVIEW_GUIDE_MODEL)
                            .into_any_element()
                    } else {
                        let uses = self.model.review_guide_model_selection.is_some()
                            || self.model.review_guide_model_mixed;
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .when(uses, |this| {
                                this.child(
                                    Button::new("review-guide-model-pick")
                                        .label(model_label)
                                        .variant(ButtonVariant::Outline)
                                        .size(ButtonSize::Xs)
                                        .aria_label(copy::REVIEW_GUIDE_MODEL)
                                        .on_click(cx.listener(
                                            |this: &mut Self,
                                             _: &ClickEvent,
                                             _: &mut Window,
                                             cx| {
                                                let _ = this.model.cycle_review_guide_model(
                                                    &this.on_command.clone(),
                                                    &this.on_refresh.clone(),
                                                );
                                                cx.notify();
                                            },
                                        )),
                                )
                            })
                            .child(
                                Switch::new("review-guide-model-toggle")
                                    .checked(uses)
                                    .disabled(
                                        !uses && self.model.text_generation_providers.is_empty(),
                                    )
                                    .aria_label(copy::USE_SEPARATE_REVIEW_GUIDE_MODEL)
                                    .on_change(cx.listener(
                                        |this: &mut Self, checked: &bool, _, cx| {
                                            let checked = *checked;
                                            let _ = this.model.toggle_review_guide_model(
                                                checked,
                                                &this.on_command.clone(),
                                                &this.on_refresh.clone(),
                                            );
                                            cx.notify();
                                        },
                                    )),
                            )
                            .into_any_element()
                    });
            section = section.child(model_row);

            let mut instructions_row = SettingsRow::new(
                copy::SEARCH_REVIEW_GUIDE_INSTRUCTIONS,
                copy::REVIEW_GUIDE_INSTRUCTIONS,
            )
            .description(copy::REVIEW_GUIDE_INSTRUCTIONS_DESCRIPTION);
            if self.model.review_guide_instructions_mixed
                || !self.model.review_guide_instructions.is_empty()
            {
                instructions_row = instructions_row.reset_action(
                    crate::ui::SettingResetButton::new(
                        "review-guide-instructions-reset",
                        copy::RESET_REVIEW_GUIDE_INSTRUCTIONS,
                    )
                    .on_click(cx.listener(
                        |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                            let _ = this.model.reset_review_guide_instructions(
                                &this.on_command.clone(),
                                &this.on_refresh.clone(),
                            );
                            cx.notify();
                        },
                    )),
                );
            }
            section = section.child(instructions_row);
            let mut block = div().flex().flex_col().gap_2().px_4().pb_3();
            block = block.child(
                TextareaField::new(
                    "review-guide-instructions-input",
                    self.inputs.review_guide_instructions.clone(),
                )
                .height(px(96.))
                .aria_label(copy::REVIEW_GUIDE_INSTRUCTIONS),
            );
            block = block.child(
                Button::new("review-guide-instructions-save")
                    .label(copy::SAVE)
                    .variant(ButtonVariant::Outline)
                    .size(ButtonSize::Xs)
                    .on_click(cx.listener(
                        |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                            let instructions = this
                                .inputs
                                .review_guide_instructions
                                .read(cx)
                                .value()
                                .to_string();
                            let _ = this.model.set_review_guide_instructions(
                                &instructions,
                                &this.on_command.clone(),
                                &this.on_refresh.clone(),
                            );
                            cx.notify();
                        },
                    )),
            );
            section = section.child(block);
        }

        let mut templates_row =
            SettingsRow::new(copy::SEARCH_FOLLOW_TEMPLATES, copy::FOLLOW_TEMPLATES_LABEL)
                .description(copy::FOLLOW_CHANGE_REQUEST_TEMPLATES)
                .control(
                    Switch::new("follow-pr-templates")
                        .checked(self.model.writing_style.follow_change_request_templates)
                        .mixed(self.model.writing_mixed.follow_change_request_templates)
                        .disabled(!self.model.can_update_settings)
                        .aria_label(copy::FOLLOW_TEMPLATES_LABEL)
                        .on_change(cx.listener(|this: &mut Self, checked: &bool, _, cx| {
                            let checked = *checked;
                            let _ = this.model.set_follow_templates(
                                checked,
                                &this.on_command.clone(),
                                &this.on_refresh.clone(),
                            );
                            cx.notify();
                        })),
                );
        if self.model.writing_mixed.follow_change_request_templates
            || !self.model.writing_style.follow_change_request_templates
        {
            templates_row = templates_row.reset_action(
                crate::ui::SettingResetButton::new(
                    "follow-pr-templates-reset",
                    copy::RESET_PR_TEMPLATES,
                )
                .on_click(cx.listener(
                    |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                        let _ = this.model.reset_follow_templates(
                            &this.on_command.clone(),
                            &this.on_refresh.clone(),
                        );
                        cx.notify();
                    },
                )),
            );
        }
        section = section.child(templates_row);

        let writer_label = if self.model.source_control_writer_model_mixed {
            copy::MIXED.to_owned()
        } else {
            self.model
                .source_control_writer_model_selection
                .as_ref()
                .map(ModelSelection::label)
                .unwrap_or_else(|| String::new())
        };
        let uses_writer = self.model.source_control_writer_model_selection.is_some()
            || self.model.source_control_writer_model_mixed;
        let writer_row =
            SettingsRow::new(copy::SEARCH_WRITER_MODEL, copy::SOURCE_CONTROL_WRITER_MODEL)
                .description(copy::SOURCE_CONTROL_WRITER_MODEL_DESCRIPTION)
                .control(if !has_targets {
                    div()
                        .text_sm()
                        .text_color(self.theme.colors.muted_foreground)
                        .child(copy::CONNECT_ENV_WRITER_MODEL)
                        .into_any_element()
                } else if uses_writer && self.model.text_generation_providers.is_empty() {
                    div()
                        .text_sm()
                        .text_color(self.theme.colors.muted_foreground)
                        .child(copy::NO_TEXT_GENERATION_PROVIDERS)
                        .into_any_element()
                } else {
                    div()
                        .flex()
                        .items_center()
                        .gap_2()
                        .when(uses_writer, |this| {
                            this.child(
                                Button::new("writer-model-pick")
                                    .label(writer_label)
                                    .variant(ButtonVariant::Outline)
                                    .size(ButtonSize::Xs)
                                    .aria_label(copy::SOURCE_CONTROL_WRITER_MODEL)
                                    .on_click(cx.listener(
                                        |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                                            let _ = this.model.cycle_source_control_writer_model(
                                                &this.on_command.clone(),
                                                &this.on_refresh.clone(),
                                            );
                                            cx.notify();
                                        },
                                    )),
                            )
                        })
                        .child(
                            Switch::new("writer-model-toggle")
                                .checked(uses_writer)
                                .disabled(
                                    !uses_writer && self.model.text_generation_providers.is_empty(),
                                )
                                .aria_label(copy::USE_SEPARATE_WRITER_MODEL)
                                .on_change(cx.listener(
                                    |this: &mut Self, checked: &bool, _, cx| {
                                        let checked = *checked;
                                        let _ = this.model.toggle_source_control_writer_model(
                                            checked,
                                            &this.on_command.clone(),
                                            &this.on_refresh.clone(),
                                        );
                                        cx.notify();
                                    },
                                )),
                        )
                        .into_any_element()
                });
        section = section.child(writer_row);
        section
    }

    fn routing_section(&self, cx: &mut Context<Self>) -> Option<FoldedSettingsSection> {
        if self.model.environments.len() < 2 {
            return None;
        }
        let summary = self
            .model
            .pull_request_routing_summary()
            .unwrap_or_else(|| copy::PR_ROUTING_OFF.to_owned());
        let mut section =
            FoldedSettingsSection::new(copy::SEARCH_PR_ROUTING, copy::PR_ROUTING_TITLE)
                .summary(summary)
                .open(true)
                .child(
                    div()
                        .px_4()
                        .py_3()
                        .text_xs()
                        .text_color(self.theme.colors.muted_foreground)
                        .child(copy::PR_ROUTING_DESCRIPTION),
                );
        for environment in &self.model.environments {
            let environment_id = environment.environment_id.clone();
            let label = environment.label.clone();
            let permission = environment.permission;
            let connected = environment.connected;
            section = section.child(
                SettingsRow::new(
                    format!("pr-routing-{}", environment.environment_id),
                    label.clone(),
                )
                .control(
                    Button::new(format!("pr-routing-pick-{}", environment.environment_id))
                        .label(permission.label())
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Xs)
                        .disabled(!connected || !self.model.can_update_settings)
                        .aria_label(copy::PR_ROUTING_ARIA.replace("{environment}", &label))
                        .on_click(cx.listener(
                            move |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                                let _ = this.model.cycle_pull_request_routing_permission(
                                    &environment_id,
                                    &this.on_command.clone(),
                                    &this.on_refresh.clone(),
                                );
                                cx.notify();
                            },
                        )),
                ),
            );
        }
        Some(section)
    }
}

impl Render for SourceControlScreen {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme.clone();
        let mut page = SettingsPageContainer::new("settings-source-control");
        match self.model.view_state() {
            SourceControlViewState::NoEnvironment => {
                page = page.child(
                    SettingsSection::new(copy::SEARCH_SOURCE_CONTROL, copy::SERVER_ENVIRONMENT)
                        .child(
                            div()
                                .px_4()
                                .py_3()
                                .text_sm()
                                .text_color(theme.colors.muted_foreground)
                                .child(copy::CONNECT_ENVIRONMENT_TO_INSPECT),
                        ),
                );
            }
            SourceControlViewState::Loading => {
                page = page.child(
                    SettingsSection::new(copy::SEARCH_SOURCE_CONTROL, copy::VERSION_CONTROL).child(
                        div().px_4().py_3().flex().flex_col().gap_2().children(
                            ["primary", "secondary"].into_iter().map(|row| {
                                Skeleton::new(format!("source-control-skeleton-{row}"))
                                    .shape(SkeletonShape::Block)
                                    .size(px(240.), px(16.))
                            }),
                        ),
                    ),
                );
            }
            SourceControlViewState::NoPermission => {
                page = page.child(
                    SettingsSection::new(copy::SEARCH_SOURCE_CONTROL, copy::SERVER_ENVIRONMENT)
                        .child(
                            div()
                                .px_4()
                                .py_3()
                                .text_sm()
                                .text_color(theme.colors.muted_foreground)
                                .child(copy::REQUEST_FAILED),
                        ),
                );
            }
            SourceControlViewState::Failed | SourceControlViewState::Empty => {
                let failed = self.model.error.is_some();
                let title = if failed {
                    copy::COULD_NOT_SCAN_SERVER_ENVIRONMENT
                } else {
                    copy::NOTHING_DETECTED_YET
                };
                let description = self
                    .model
                    .error
                    .clone()
                    .unwrap_or_else(|| copy::INSTALL_GIT_ON_SERVER.to_owned());
                page = page.child(
                    SettingsSection::new(copy::SEARCH_SOURCE_CONTROL, copy::SERVER_ENVIRONMENT)
                        .child(
                            Empty::new("source-control-empty")
                                .icon(IconName::Folder, EmptyMediaVariant::Icon)
                                .title(title)
                                .description(description)
                                .action(
                                    Button::new("source-control-scan-empty")
                                        .label(copy::SCAN)
                                        .variant(ButtonVariant::Outline)
                                        .size(ButtonSize::Sm)
                                        .on_click(cx.listener(
                                            |this: &mut Self,
                                             _: &ClickEvent,
                                             _: &mut Window,
                                             cx| {
                                                let _ = this.model.scan_environment(
                                                    &this.on_command.clone(),
                                                    &this.on_refresh.clone(),
                                                );
                                                cx.notify();
                                            },
                                        )),
                                ),
                        ),
                );
            }
            SourceControlViewState::Ready => {
                let vcs_title = self.model.environment_title(copy::VERSION_CONTROL);
                let mut vcs_section = SettingsSection::new(copy::SEARCH_SOURCE_CONTROL, vcs_title);
                let scan = IconButton::new("source-control-scan", IconName::ChevronDown)
                    .label(copy::RESCAN_SERVER_ENVIRONMENT)
                    .tooltip(copy::RESCAN_GIT_AND_HOSTING)
                    .variant(ButtonVariant::GhostMuted)
                    .size(ButtonSize::IconXs)
                    .on_click(cx.listener(
                        |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                            let _ = this.model.scan_environment(
                                &this.on_command.clone(),
                                &this.on_refresh.clone(),
                            );
                            cx.notify();
                        },
                    ));
                vcs_section = vcs_section.child(
                    SettingsRow::new("source-control-rescan-row", copy::SERVER_ENVIRONMENT)
                        .control(scan),
                );
                for item in &self.model.version_control_systems {
                    let mut row =
                        SettingsRow::new(format!("vcs-{}", item.kind), item.label.clone())
                            .description(self.model.vcs_summary(item))
                            .status(item.version.clone().unwrap_or_default());
                    if item.is_coming_soon() {
                        row = row.control(
                            Badge::new(format!("vcs-coming-soon-{}", item.kind), copy::COMING_SOON)
                                .variant(BadgeVariant::Warning)
                                .size(BadgeSize::Sm),
                        );
                    } else {
                        row = row.control(
                            Switch::new(format!("vcs-available-{}", item.kind))
                                .checked(item.is_available())
                                .disabled(true)
                                .aria_label(item.label.clone()),
                        );
                    }
                    vcs_section = vcs_section.child(row);
                }
                page = page.child(vcs_section);

                let provider_title = if self.model.version_control_systems.is_empty() {
                    self.model.environment_title(copy::SOURCE_CONTROL_PROVIDERS)
                } else {
                    copy::SOURCE_CONTROL_PROVIDERS.to_owned()
                };
                let mut providers_section =
                    SettingsSection::new("source-control-providers", provider_title);
                let visible = self
                    .model
                    .visible_providers(self.scroll_top, self.viewport_height);
                for (index, provider) in visible {
                    providers_section = self.provider_row(index, provider, providers_section, cx);
                }
                page = page.child(providers_section);
            }
        }

        let has_targets = self.model.has_server_targets();
        let mut writing = self.writing_section(cx);
        if !has_targets {
            writing = writing.child(
                div()
                    .px_4()
                    .py_2()
                    .text_xs()
                    .text_color(theme.colors.muted_foreground)
                    .child(copy::CONNECT_ENVIRONMENT_TO_INSPECT),
            );
        }
        page = page.child(writing);
        if let Some(routing) = self.routing_section(cx) {
            page = page.child(routing);
        }

        let mut root = div()
            .id("settings-source-control-screen")
            .size_full()
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground)
            .text_size(theme.typography.interface_size)
            .child(div().p_8().w_full().child(page));
        if !self.model.toasts.is_empty() {
            let mut stack = ToastStack::new("source-control-toasts", ToastPosition::BottomRight);
            for toast in &self.model.toasts {
                stack = stack.toast(toast.clone());
            }
            root = root.child(stack);
        }
        root
    }
}

pub fn open_screen(
    cx: &mut App,
    theme: Theme,
    model: SourceControlModel,
    on_command: OnCommand,
    on_refresh: OnRefresh,
) -> Task<Result<(AnyWindowHandle, Entity<SourceControlScreen>)>> {
    gpui_kit::open_window(WindowOptions::default(), cx, move |window, cx| {
        let theme = theme.clone();
        crate::theme::apply_to_gpui_kit(&theme, cx);
        let model = model.clone();
        let on_command = Arc::clone(&on_command);
        let on_refresh = Arc::clone(&on_refresh);
        cx.new(move |cx| SourceControlScreen::new(theme, model, on_command, on_refresh, window, cx))
    })
}

/// The screen is written against recorded data. It opens the web app until it reads the server.
pub const SCREEN_ID: &str = "S24";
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
