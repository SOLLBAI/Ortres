//! Settings â†’ Integrations, following `IntegrationsSettings.tsx`, `IssueTrackerSettings.tsx`
//! and the issue tracker helpers in `packages/client-runtime/src/state/issueTrackers.ts`.
//!
//! The screen reads recorded data from `fixture.json`, routes every mutation through
//! `IntegrationsModel::perform_command`, takes its tokens from `crate::theme::Theme` (F2), and
//! draws its controls with `crate::ui` (F3). Long tracker lists draw only the rows near the
//! viewport.

pub mod strings;

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::ops::Range;
use std::sync::Arc;

use gpui_kit::component::IconName;
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;

use crate::theme::Theme;
use crate::ui::{
    Badge, BadgeVariant, Button, ButtonSize, ButtonVariant, IconButton, SettingsPageContainer,
    SettingsRow, SettingsSection, Skeleton, SkeletonShape, Spinner, SpinnerSize, SpinnerTone,
    Switch, SwitchSize, ToastData, ToastPosition, ToastStack, ToastType,
};

pub use strings as copy;

pub const BROWSER_VIEWPORT_MIN_DIMENSION: u32 = 240;
pub const BROWSER_VIEWPORT_MAX_DIMENSION: u32 = 3840;
pub const BROWSER_VIEWPORT_MAX_AREA: u32 = 3840 * 2160;
pub const BROWSER_CUSTOM_SEARCH_URL_MAX_LENGTH: usize = 2048;
pub const BROWSER_RESPONSIVE_SEED_WIDTH: u32 = 1280;
pub const BROWSER_RESPONSIVE_SEED_HEIGHT: u32 = 800;
pub const PREVIEW_ZOOM_LEVELS: [f32; 17] = [
    0.25, 0.33, 0.5, 0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, 4.0, 5.0,
];
pub const BROWSER_SLEEP_OPTIONS: [u32; 5] = [0, 5, 10, 30, 60];
pub const BROWSER_RECORDING_FRAME_RATES: [u32; 2] = [30, 60];
pub const BROWSER_SEARCH_ENGINES: [&str; 7] = [
    "duckduckgo",
    "google",
    "bing",
    "brave",
    "kagi",
    "ecosia",
    "custom",
];
pub const ISSUE_TRACKER_MAX_ADDITIONAL_SCOPES: usize = 5;

pub const ARCHIVED_ROW_CHUNK_SIZE: usize = 50;
pub const ESTIMATED_INTEGRATION_ROW_PX: f32 = 67.0;
pub const INTEGRATION_OVERSCAN_PX: f32 = 1200.0;

/// Result of one server mutation. The web helpers `useAtomCommand`, `squashAtomCommandFailure`
/// and `formatEnvironmentQueryError` are not available in `ortres-client`; their normalized
/// result arrives through this callback.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum ActionOutcome {
    Success,
    Failure(String),
    Interrupted,
}

pub type OnCommand = Arc<dyn Fn(&IntegrationCommand) -> ActionOutcome + Send + Sync>;
pub type OnRefresh = Arc<dyn Fn() + Send + Sync>;

/// Every server write made by this screen goes through one of these commands.
#[derive(Clone, Debug, PartialEq)]
pub enum IntegrationCommand {
    UpdateBrowser {
        key: String,
        value: Value,
    },
    UpdateDevice {
        key: String,
        value: bool,
    },
    ConnectIssueTracker {
        environment_id: String,
        tracker: String,
        account_id: Option<String>,
        token: Option<String>,
        add_account: bool,
        base_url: Option<String>,
    },
    BindIssueTrackerProject {
        environment_id: String,
        project_id: String,
        tracker: String,
        account_id: Option<String>,
        binding: Option<IssueTrackerProjectBinding>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub enum PreviewViewportSetting {
    Fill,
    Freeform {
        width: u32,
        height: u32,
    },
    Preset {
        preset_id: String,
        width: u32,
        height: u32,
    },
}

impl PreviewViewportSetting {
    pub fn select_value(&self) -> String {
        match self {
            Self::Fill => "fill".to_owned(),
            Self::Freeform { .. } => "responsive".to_owned(),
            Self::Preset { preset_id, .. } => preset_id.clone(),
        }
    }

    pub fn select_label(&self) -> String {
        match self {
            Self::Fill => copy::FILL_PANEL.to_owned(),
            Self::Freeform { .. } => copy::RESPONSIVE.to_owned(),
            Self::Preset { preset_id, .. } => preset_label(preset_id).to_owned(),
        }
    }

    pub fn size(&self) -> Option<(u32, u32)> {
        match self {
            Self::Fill => None,
            Self::Freeform { width, height } | Self::Preset { width, height, .. } => {
                Some((*width, *height))
            }
        }
    }

    pub fn rotate(&self) -> Option<Self> {
        match self {
            Self::Fill => None,
            Self::Freeform { width, height } => Some(Self::Freeform {
                width: *height,
                height: *width,
            }),
            Self::Preset {
                preset_id,
                width,
                height,
            } => Some(Self::Preset {
                preset_id: preset_id.clone(),
                width: *height,
                height: *width,
            }),
        }
    }
}

pub fn valid_viewport_dimension(value: u32) -> bool {
    (BROWSER_VIEWPORT_MIN_DIMENSION..=BROWSER_VIEWPORT_MAX_DIMENSION).contains(&value)
}

pub fn valid_viewport_size(width: u32, height: u32) -> bool {
    valid_viewport_dimension(width)
        && valid_viewport_dimension(height)
        && width.saturating_mul(height) <= BROWSER_VIEWPORT_MAX_AREA
}

pub fn preset_label(preset_id: &str) -> &'static str {
    match preset_id {
        "iphone-se" => "iPhone SE",
        "iphone-xr" => "iPhone XR",
        "iphone-12-pro" => "iPhone 12 Pro",
        "iphone-14-pro-max" => "iPhone 14 Pro Max",
        "pixel-7" => "Pixel 7",
        "samsung-galaxy-s8-plus" => "Samsung Galaxy S8+",
        "samsung-galaxy-s20-ultra" => "Samsung Galaxy S20 Ultra",
        "ipad-mini" => "iPad Mini",
        "ipad-air" => "iPad Air",
        "ipad-pro" => "iPad Pro",
        "surface-pro-7" => "Surface Pro 7",
        "surface-duo" => "Surface Duo",
        "galaxy-z-fold-5" => "Galaxy Z Fold 5",
        "asus-zenbook-fold" => "Asus Zenbook Fold",
        "samsung-galaxy-a51-71" => "Samsung Galaxy A51/71",
        "nest-hub" => "Nest Hub",
        "nest-hub-max" => "Nest Hub Max",
        _ => "Responsive",
    }
}

pub fn preset_size(preset_id: &str) -> Option<(u32, u32)> {
    Some(match preset_id {
        "iphone-se" => (375, 667),
        "iphone-xr" => (414, 896),
        "iphone-12-pro" => (390, 844),
        "iphone-14-pro-max" => (430, 932),
        "pixel-7" => (412, 915),
        "samsung-galaxy-s8-plus" => (360, 740),
        "samsung-galaxy-s20-ultra" => (412, 915),
        "ipad-mini" => (768, 1024),
        "ipad-air" => (820, 1180),
        "ipad-pro" => (1024, 1366),
        "surface-pro-7" => (912, 1368),
        "surface-duo" => (540, 720),
        "galaxy-z-fold-5" => (344, 882),
        "asus-zenbook-fold" => (853, 1280),
        "samsung-galaxy-a51-71" => (412, 914),
        "nest-hub" => (1024, 600),
        "nest-hub-max" => (1280, 800),
        _ => return None,
    })
}

pub fn is_valid_search_url_template(value: &str) -> bool {
    value.len() <= BROWSER_CUSTOM_SEARCH_URL_MAX_LENGTH
        && value.contains("%s")
        && (value.starts_with("http://") || value.starts_with("https://"))
}

pub fn zoom_label(zoom: f32) -> String {
    format!("{}%", (zoom * 100.0).round())
}

#[derive(Clone, Debug, PartialEq)]
pub struct BrowserSettings {
    pub enable_agent_browser_access: bool,
    pub viewport: PreviewViewportSetting,
    pub zoom: f32,
    pub appearance: String,
    pub recording_frame_rate: u32,
    pub recording_show_key_presses: bool,
    pub recording_show_mouse_presses: bool,
    pub link_target: String,
    pub search_engine: String,
    pub custom_search_url: String,
    pub auto_show_floating_preview: bool,
    pub sleep_after_minutes: u32,
    pub pull_request_links_open_in_app: bool,
}

impl Default for BrowserSettings {
    fn default() -> Self {
        Self {
            enable_agent_browser_access: true,
            viewport: PreviewViewportSetting::Fill,
            zoom: 1.0,
            appearance: "system".into(),
            recording_frame_rate: 30,
            recording_show_key_presses: false,
            recording_show_mouse_presses: true,
            link_target: "system".into(),
            search_engine: "duckduckgo".into(),
            custom_search_url: String::new(),
            auto_show_floating_preview: true,
            sleep_after_minutes: 10,
            pull_request_links_open_in_app: true,
        }
    }
}

impl BrowserSettings {
    fn from_json(value: &Value) -> Self {
        let mut settings = Self::default();
        macro_rules! boolean {
            ($field:ident, $key:literal) => {
                if let Some(value) = value.get($key).and_then(Value::as_bool) {
                    settings.$field = value;
                }
            };
        }
        boolean!(enable_agent_browser_access, "enableAgentBrowserAccess");
        boolean!(recording_show_key_presses, "browserRecordingShowKeyPresses");
        boolean!(
            recording_show_mouse_presses,
            "browserRecordingShowMousePresses"
        );
        boolean!(auto_show_floating_preview, "browserAutoShowFloatingPreview");
        boolean!(pull_request_links_open_in_app, "pullRequestLinksOpenInApp");
        if let Some(value) = value
            .get("browserDefaultZoomFactor")
            .and_then(Value::as_f64)
        {
            let zoom = value as f32;
            if PREVIEW_ZOOM_LEVELS
                .iter()
                .any(|level| (level - zoom).abs() < 0.005)
            {
                settings.zoom = zoom;
            }
        }
        if let Some(value) = value
            .get("browserDefaultAppearance")
            .and_then(Value::as_str)
        {
            if ["system", "light", "dark"].contains(&value) {
                settings.appearance = value.to_owned();
            }
        }
        if let Some(value) = value
            .get("browserRecordingFrameRate")
            .and_then(Value::as_u64)
        {
            if BROWSER_RECORDING_FRAME_RATES.contains(&(value as u32)) {
                settings.recording_frame_rate = value as u32;
            }
        }
        if let Some(value) = value.get("browserLinkTarget").and_then(Value::as_str) {
            if ["system", "app"].contains(&value) {
                settings.link_target = value.to_owned();
            }
        }
        if let Some(value) = value.get("browserSearchEngine").and_then(Value::as_str) {
            if BROWSER_SEARCH_ENGINES.contains(&value) {
                settings.search_engine = value.to_owned();
            }
        }
        if let Some(value) = value.get("browserCustomSearchUrl").and_then(Value::as_str) {
            settings.custom_search_url = value.to_owned();
        }
        if let Some(value) = value
            .get("browserSleepAfterMinutes")
            .and_then(Value::as_u64)
        {
            if BROWSER_SLEEP_OPTIONS.contains(&(value as u32)) {
                settings.sleep_after_minutes = value as u32;
            }
        }
        if let Some(viewport) = value.get("browserDefaultViewport") {
            settings.viewport = viewport_from_json(viewport);
        }
        settings
    }

    fn apply(&mut self, key: &str, value: &Value) -> bool {
        match key {
            "enableAgentBrowserAccess" => {
                let Some(value) = value.as_bool() else {
                    return false;
                };
                self.enable_agent_browser_access = value;
            }
            "browserDefaultViewport" => self.viewport = viewport_from_json(value),
            "browserDefaultZoomFactor" => {
                let Some(zoom) = value.as_f64().map(|zoom| zoom as f32) else {
                    return false;
                };
                if !PREVIEW_ZOOM_LEVELS
                    .iter()
                    .any(|level| (level - zoom).abs() < 0.005)
                {
                    return false;
                }
                self.zoom = zoom;
            }
            "browserDefaultAppearance" => {
                let Some(value) = value.as_str() else {
                    return false;
                };
                if !["system", "light", "dark"].contains(&value) {
                    return false;
                }
                self.appearance = value.to_owned();
            }
            "browserRecordingFrameRate" => {
                let Some(rate) = value.as_u64().map(|rate| rate as u32) else {
                    return false;
                };
                if !BROWSER_RECORDING_FRAME_RATES.contains(&rate) {
                    return false;
                }
                self.recording_frame_rate = rate;
            }
            "browserRecordingShowKeyPresses" => {
                let Some(value) = value.as_bool() else {
                    return false;
                };
                self.recording_show_key_presses = value;
            }
            "browserRecordingShowMousePresses" => {
                let Some(value) = value.as_bool() else {
                    return false;
                };
                self.recording_show_mouse_presses = value;
            }
            "browserLinkTarget" => {
                let Some(value) = value.as_str() else {
                    return false;
                };
                if !["system", "app"].contains(&value) {
                    return false;
                }
                self.link_target = value.to_owned();
            }
            "browserSearchEngine" => {
                let Some(value) = value.as_str() else {
                    return false;
                };
                if !BROWSER_SEARCH_ENGINES.contains(&value) {
                    return false;
                }
                self.search_engine = value.to_owned();
            }
            "browserCustomSearchUrl" => {
                let Some(value) = value.as_str() else {
                    return false;
                };
                self.custom_search_url = value.trim().to_owned();
            }
            "browserAutoShowFloatingPreview" => {
                let Some(value) = value.as_bool() else {
                    return false;
                };
                self.auto_show_floating_preview = value;
            }
            "browserSleepAfterMinutes" => {
                let Some(value) = value.as_u64().map(|value| value as u32) else {
                    return false;
                };
                if !BROWSER_SLEEP_OPTIONS.contains(&value) {
                    return false;
                }
                self.sleep_after_minutes = value;
            }
            "pullRequestLinksOpenInApp" => {
                let Some(value) = value.as_bool() else {
                    return false;
                };
                self.pull_request_links_open_in_app = value;
            }
            _ => return false,
        }
        true
    }

    pub fn viewport_labels() -> Vec<(&'static str, &'static str)> {
        vec![("fill", copy::FILL_PANEL), ("responsive", copy::RESPONSIVE)]
    }

    pub fn search_engine_label(&self) -> String {
        match self.search_engine.as_str() {
            "duckduckgo" => copy::DUCK_DUCK_GO.to_owned(),
            "google" => copy::GOOGLE.to_owned(),
            "bing" => copy::BING.to_owned(),
            "brave" => copy::BRAVE_SEARCH.to_owned(),
            "kagi" => copy::KAGI.to_owned(),
            "ecosia" => copy::ECOSIA.to_owned(),
            "custom" => copy::CUSTOM.to_owned(),
            other => other.to_owned(),
        }
    }

    pub fn appearance_label(&self) -> String {
        match self.appearance.as_str() {
            "light" => copy::LIGHT.to_owned(),
            "dark" => copy::DARK.to_owned(),
            _ => copy::SYSTEM.to_owned(),
        }
    }

    pub fn link_target_label(&self) -> String {
        if self.link_target == "app" {
            "Ortres".to_owned()
        } else {
            copy::YOUR_DEFAULT_BROWSER.to_owned()
        }
    }

    pub fn sleep_label(minutes: u32) -> &'static str {
        match minutes {
            0 => copy::NEVER,
            5 => copy::AFTER_5_MINUTES,
            10 => copy::AFTER_10_MINUTES,
            30 => copy::AFTER_30_MINUTES,
            60 => copy::AFTER_1_HOUR,
            _ => copy::AFTER_10_MINUTES,
        }
    }
}

fn viewport_from_json(value: &Value) -> PreviewViewportSetting {
    match value.get("_tag").and_then(Value::as_str) {
        Some("fill") => PreviewViewportSetting::Fill,
        Some("preset") => {
            let preset_id = value
                .get("presetId")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let width = value.get("width").and_then(Value::as_u64).unwrap_or(0) as u32;
            let height = value.get("height").and_then(Value::as_u64).unwrap_or(0) as u32;
            if preset_id.is_empty() || !valid_viewport_size(width, height) {
                PreviewViewportSetting::Fill
            } else {
                PreviewViewportSetting::Preset {
                    preset_id,
                    width,
                    height,
                }
            }
        }
        Some("freeform") => {
            let width = value.get("width").and_then(Value::as_u64).unwrap_or(0) as u32;
            let height = value.get("height").and_then(Value::as_u64).unwrap_or(0) as u32;
            if valid_viewport_size(width, height) {
                PreviewViewportSetting::Freeform { width, height }
            } else {
                PreviewViewportSetting::Fill
            }
        }
        _ => PreviewViewportSetting::Fill,
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct DeviceSettings {
    pub enable_device_support: bool,
    pub enable_agent_device_access: bool,
    pub can_configure: bool,
    pub supports_tool_update: bool,
    pub supports_tool_inspection: bool,
    pub hub_needs_update: bool,
    pub agent_needs_update: bool,
    pub pending: Option<String>,
    pub update_error: Option<String>,
}

impl DeviceSettings {
    fn from_json(value: &Value) -> Self {
        Self {
            enable_device_support: value
                .get("enableDeviceSupport")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            enable_agent_device_access: value
                .get("enableAgentDeviceAccess")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            can_configure: value
                .get("canConfigure")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            supports_tool_update: value
                .get("supportsToolUpdate")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            supports_tool_inspection: value
                .get("supportsToolInspection")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            hub_needs_update: value
                .get("hubNeedsUpdate")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            agent_needs_update: value
                .get("agentNeedsUpdate")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            pending: None,
            update_error: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueTrackerScope {
    pub key: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueTrackerProjectBinding {
    pub tracker: String,
    pub account_id: Option<String>,
    pub scope: String,
    pub additional_scopes: Vec<String>,
}

impl IssueTrackerProjectBinding {
    pub fn scopes(&self) -> Vec<String> {
        let mut scopes = vec![self.scope.clone()];
        scopes.extend(self.additional_scopes.iter().cloned());
        scopes
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueTrackerProject {
    pub id: String,
    pub title: String,
    pub environment_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueTrackerConnection {
    pub tracker: String,
    pub display_name: String,
    pub workspace: Option<String>,
    pub connected: bool,
    pub account: Option<String>,
    pub account_id: Option<String>,
    pub base_url: Option<String>,
    pub base_url_placeholder: Option<String>,
    pub requires_base_url: bool,
    pub credential_label: String,
    pub credential_help_url: Option<String>,
    pub scope_noun: String,
    pub scopes: Vec<IssueTrackerScope>,
    pub detail: Option<String>,
    pub busy: bool,
    pub failure: Option<String>,
    pub expanded: bool,
    pub base_url_draft: String,
}

impl IssueTrackerConnection {
    pub fn usable(&self) -> bool {
        self.connected && self.account.is_some()
    }

    pub fn rejected(&self) -> bool {
        self.connected && self.account.is_none()
    }
}

#[derive(Clone, Debug, Default)]
pub struct IssueTrackerState {
    pub can_edit: bool,
    pub can_add_accounts: bool,
    pub is_loading: bool,
    pub error: Option<String>,
    pub disconnected: bool,
    pub can_read: bool,
    pub projects: Vec<IssueTrackerProject>,
    pub trackers: Vec<IssueTrackerConnection>,
    pub accounts: Vec<IssueTrackerConnection>,
    pub bindings: BTreeMap<String, IssueTrackerProjectBinding>,
    pub account_bindings: BTreeMap<String, IssueTrackerProjectBinding>,
    pub picks: BTreeMap<String, Vec<String>>,
    pub saving: bool,
    pub refreshing: bool,
}

impl IssueTrackerState {
    pub fn all_bindings(&self) -> BTreeMap<String, IssueTrackerProjectBinding> {
        let mut merged = self.account_bindings.clone();
        merged.extend(self.bindings.clone());
        merged
    }

    pub fn view_state(&self) -> IssueTrackerViewState {
        if self.is_loading {
            IssueTrackerViewState::Loading
        } else if self.disconnected {
            IssueTrackerViewState::Disconnected
        } else if self.error.is_some() {
            IssueTrackerViewState::Failed
        } else if !self.can_read {
            IssueTrackerViewState::NoPermission
        } else if self.trackers.is_empty() {
            IssueTrackerViewState::Empty
        } else {
            IssueTrackerViewState::Ready
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum IssueTrackerViewState {
    Loading,
    Empty,
    Failed,
    NoPermission,
    Disconnected,
    Ready,
}

pub fn issue_tracker_bindings(
    bindings: &BTreeMap<String, IssueTrackerProjectBinding>,
    account_bindings: &BTreeMap<String, IssueTrackerProjectBinding>,
) -> BTreeMap<String, IssueTrackerProjectBinding> {
    let mut merged = account_bindings.clone();
    merged.extend(bindings.clone());
    merged
}

fn binding_is_for(
    binding: &IssueTrackerProjectBinding,
    tracker: &str,
    account_id: Option<&str>,
) -> bool {
    binding.tracker == tracker && binding.account_id.as_deref() == account_id
}

pub fn bound_issue_tracker_scopes(
    tracker: &str,
    account_id: Option<&str>,
    binding: Option<&IssueTrackerProjectBinding>,
) -> Vec<String> {
    binding
        .filter(|binding| binding_is_for(binding, tracker, account_id))
        .map(IssueTrackerProjectBinding::scopes)
        .unwrap_or_default()
}

pub fn issue_tracker_binding_for(
    tracker: &str,
    account_id: Option<&str>,
    current: &[String],
    scopes: &[String],
) -> Option<IssueTrackerProjectBinding> {
    let kept: Vec<String> = current
        .iter()
        .filter(|key| scopes.contains(key))
        .cloned()
        .collect();
    let rest: Vec<String> = scopes
        .iter()
        .filter(|key| !kept.contains(key))
        .cloned()
        .collect();
    let mut ordered = kept;
    ordered.extend(rest);
    let scope = ordered.first()?.clone();
    Some(IssueTrackerProjectBinding {
        tracker: tracker.to_owned(),
        account_id: account_id.map(str::to_owned),
        additional_scopes: ordered.into_iter().skip(1).collect(),
        scope,
    })
}

pub fn issue_tracker_scope_options(
    tracker: &IssueTrackerConnection,
    bound: &[String],
) -> Vec<(String, String, bool)> {
    let offered: HashSet<&str> = tracker
        .scopes
        .iter()
        .map(|scope| scope.key.as_str())
        .collect();
    let full = bound.len() > ISSUE_TRACKER_MAX_ADDITIONAL_SCOPES;
    let mut options: Vec<(String, String)> = tracker
        .scopes
        .iter()
        .map(|scope| (scope.key.clone(), scope.name.clone()))
        .collect();
    for key in bound.iter().filter(|key| !offered.contains(key.as_str())) {
        options.push((key.clone(), key.clone()));
    }
    options
        .into_iter()
        .map(|(key, name)| {
            let addable = !full || bound.contains(&key);
            (key, name, addable)
        })
        .collect()
}

pub fn has_issue_tracker_teams(
    tracker: &IssueTrackerConnection,
    bindings: &BTreeMap<String, IssueTrackerProjectBinding>,
) -> bool {
    !tracker.scopes.is_empty()
        || bindings
            .values()
            .any(|binding| binding_is_for(binding, &tracker.tracker, tracker.account_id.as_deref()))
}

pub fn issue_tracker_summary(
    tracker: &IssueTrackerConnection,
    bindings: &BTreeMap<String, IssueTrackerProjectBinding>,
) -> String {
    if !tracker.connected {
        return copy::NOT_CONNECTED.to_owned();
    }
    let Some(account) = tracker.account.as_deref() else {
        return tracker
            .detail
            .clone()
            .unwrap_or_else(|| copy::REJECTED_CREDENTIAL.to_owned());
    };
    let linked = bindings
        .values()
        .filter(|binding| binding_is_for(binding, &tracker.tracker, tracker.account_id.as_deref()))
        .count();
    if linked == 0 {
        return copy::CONNECTED_NO_PROJECTS.replace("{account}", account);
    }
    if linked == 1 {
        return copy::CONNECTED_ONE_PROJECT.replace("{account}", account);
    }
    copy::CONNECTED_PROJECTS
        .replace("{account}", account)
        .replace("{count}", &linked.to_string())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrackerRowData {
    pub tracker: IssueTrackerConnection,
    pub can_add_account: bool,
    pub usable: bool,
    pub summary: String,
}

#[derive(Clone, Debug)]
pub struct IntegrationsModel {
    pub environment_id: String,
    pub project_scope: bool,
    pub can_write: bool,
    pub can_read: bool,
    pub disconnected: bool,
    pub is_loading: bool,
    pub error: Option<String>,
    pub desktop: bool,
    pub browser: BrowserSettings,
    pub device: DeviceSettings,
    pub issue_tracker: IssueTrackerState,
    pub pending_keys: BTreeSet<String>,
    pub toasts: Vec<ToastData>,
}

impl IntegrationsModel {
    pub fn from_fixture(value: &Value) -> Self {
        let browser = value
            .get("browser")
            .map(BrowserSettings::from_json)
            .unwrap_or_default();
        let device = value
            .get("device")
            .map(DeviceSettings::from_json)
            .unwrap_or_else(|| DeviceSettings::from_json(&serde_json::json!({})));
        let issue = value
            .get("issueTracker")
            .cloned()
            .unwrap_or_else(|| serde_json::json!({}));
        let projects = issue
            .get("projects")
            .and_then(Value::as_array)
            .map(|projects| {
                projects
                    .iter()
                    .filter_map(|project| {
                        Some(IssueTrackerProject {
                            id: project.get("id").and_then(Value::as_str)?.to_owned(),
                            title: project.get("title").and_then(Value::as_str)?.to_owned(),
                            environment_id: project
                                .get("environmentId")
                                .and_then(Value::as_str)?
                                .to_owned(),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        fn tracker_from_json(value: &Value) -> Option<IssueTrackerConnection> {
            Some(IssueTrackerConnection {
                tracker: value.get("tracker").and_then(Value::as_str)?.to_owned(),
                display_name: value.get("displayName").and_then(Value::as_str)?.to_owned(),
                workspace: value
                    .get("workspace")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                connected: value
                    .get("connected")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                account: value
                    .get("account")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                account_id: value
                    .get("accountId")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                base_url: value
                    .get("baseUrl")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                base_url_placeholder: value
                    .get("baseUrlPlaceholder")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                requires_base_url: value
                    .get("requiresBaseUrl")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                credential_label: value
                    .get("credentialLabel")
                    .and_then(Value::as_str)
                    .unwrap_or("API key")
                    .to_owned(),
                credential_help_url: value
                    .get("credentialHelpUrl")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                scope_noun: value
                    .get("scopeNoun")
                    .and_then(Value::as_str)
                    .unwrap_or("team")
                    .to_owned(),
                scopes: value
                    .get("scopes")
                    .and_then(Value::as_array)
                    .map(|scopes| {
                        scopes
                            .iter()
                            .filter_map(|scope| {
                                Some(IssueTrackerScope {
                                    key: scope.get("key").and_then(Value::as_str)?.to_owned(),
                                    name: scope.get("name").and_then(Value::as_str)?.to_owned(),
                                })
                            })
                            .collect()
                    })
                    .unwrap_or_default(),
                detail: value
                    .get("detail")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                busy: false,
                failure: None,
                expanded: false,
                base_url_draft: value
                    .get("baseUrl")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_owned(),
            })
        }
        fn readings_from_json<F>(
            value: Option<&Value>,
            mut read: F,
        ) -> BTreeMap<String, IssueTrackerProjectBinding>
        where
            F: FnMut(&str, &Value) -> Option<IssueTrackerProjectBinding>,
        {
            let mut map = BTreeMap::new();
            if let Some(object) = value.and_then(Value::as_object) {
                for (project_id, binding) in object {
                    if let Some(binding) = read(project_id, binding) {
                        map.insert(project_id.clone(), binding);
                    }
                }
            }
            map
        }
        let read_binding = |_: &str, value: &Value| -> Option<IssueTrackerProjectBinding> {
            let tracker = value.get("tracker").and_then(Value::as_str)?.to_owned();
            let scope = value.get("scope").and_then(Value::as_str)?.to_owned();
            let account_id = value
                .get("accountId")
                .and_then(Value::as_str)
                .map(str::to_owned);
            let additional_scopes = value
                .get("additionalScopes")
                .and_then(Value::as_array)
                .map(|scopes| {
                    scopes
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            Some(IssueTrackerProjectBinding {
                tracker,
                account_id,
                scope,
                additional_scopes,
            })
        };
        let bindings = readings_from_json(issue.get("bindings"), read_binding);
        let account_bindings = readings_from_json(issue.get("accountBindings"), read_binding);
        let tracker = IssueTrackerState {
            can_edit: issue
                .get("canEdit")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            can_add_accounts: issue
                .get("canAddAccounts")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            is_loading: issue
                .get("isLoading")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            error: issue
                .get("error")
                .and_then(Value::as_str)
                .map(str::to_owned),
            disconnected: issue
                .get("disconnected")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            can_read: issue
                .get("canRead")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            projects,
            trackers: issue
                .get("trackers")
                .and_then(Value::as_array)
                .map(|trackers| trackers.iter().filter_map(tracker_from_json).collect())
                .unwrap_or_default(),
            accounts: issue
                .get("accounts")
                .and_then(Value::as_array)
                .map(|accounts| accounts.iter().filter_map(tracker_from_json).collect())
                .unwrap_or_default(),
            bindings,
            account_bindings,
            picks: BTreeMap::new(),
            saving: false,
            refreshing: false,
        };
        Self {
            environment_id: value
                .get("environmentId")
                .and_then(Value::as_str)
                .unwrap_or("env-local")
                .to_owned(),
            project_scope: value
                .get("projectScope")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            can_write: value
                .get("canWrite")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            can_read: value
                .get("canRead")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            disconnected: value
                .get("disconnected")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            is_loading: value
                .get("isLoading")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            error: value
                .get("error")
                .and_then(Value::as_str)
                .map(str::to_owned),
            desktop: value
                .get("desktop")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            browser,
            device,
            issue_tracker: tracker,
            pending_keys: BTreeSet::new(),
            toasts: Vec::new(),
        }
    }

    pub fn recorded() -> Self {
        Self::from_fixture(
            &serde_json::from_str(include_str!("fixture.json")).unwrap_or(Value::Null),
        )
    }

    pub fn tracker_rows(&self) -> Vec<TrackerRowData> {
        let bindings = self.issue_tracker.all_bindings();
        let mut rows = Vec::new();
        for tracker in &self.issue_tracker.trackers {
            let added: Vec<&IssueTrackerConnection> = self
                .issue_tracker
                .accounts
                .iter()
                .filter(|account| account.tracker == tracker.tracker)
                .collect();
            let can_add =
                self.issue_tracker.can_add_accounts && (tracker.connected || !added.is_empty());
            for account in std::iter::once(tracker).chain(added) {
                rows.push(TrackerRowData {
                    can_add_account: can_add && account.account_id.is_none(),
                    usable: account.usable(),
                    summary: issue_tracker_summary(account, &bindings),
                    tracker: account.clone(),
                });
            }
        }
        rows
    }

    pub fn visible_row_range(&self, scroll_top: f32, viewport_height: f32) -> Range<usize> {
        visible_row_range(scroll_top, viewport_height, self.tracker_rows().len())
    }

    pub fn perform_command(
        &mut self,
        key: &str,
        command: &IntegrationCommand,
        on_command: &OnCommand,
        on_refresh: &OnRefresh,
    ) -> ActionOutcome {
        if !self.can_write || self.pending_keys.contains(key) {
            return ActionOutcome::Interrupted;
        }
        self.pending_keys.insert(key.to_owned());
        let outcome = on_command(command);
        match &outcome {
            ActionOutcome::Success => on_refresh(),
            ActionOutcome::Failure(error) => {
                let title = match command {
                    IntegrationCommand::ConnectIssueTracker { .. } => copy::REQUEST_FAILED,
                    _ => copy::REQUEST_FAILED,
                };
                self.toasts.push(
                    ToastData::new(format!("integration-toast-{}", self.toasts.len()), title)
                        .type_(ToastType::Error)
                        .description(error.clone()),
                );
            }
            ActionOutcome::Interrupted => {}
        }
        self.pending_keys.remove(key);
        outcome
    }

    pub fn update_browser(
        &mut self,
        key: &str,
        value: Value,
        on_command: &OnCommand,
        on_refresh: &OnRefresh,
    ) -> ActionOutcome {
        let mut next = self.browser.clone();
        if !next.apply(key, &value) {
            return ActionOutcome::Interrupted;
        }
        let command = IntegrationCommand::UpdateBrowser {
            key: key.to_owned(),
            value,
        };
        let outcome =
            self.perform_command(&format!("browser:{key}"), &command, on_command, on_refresh);
        if outcome == ActionOutcome::Success {
            self.browser = next;
        }
        outcome
    }

    pub fn update_device(
        &mut self,
        key: &str,
        value: bool,
        on_command: &OnCommand,
        on_refresh: &OnRefresh,
    ) -> ActionOutcome {
        let command = IntegrationCommand::UpdateDevice {
            key: key.to_owned(),
            value,
        };
        let outcome =
            self.perform_command(&format!("device:{key}"), &command, on_command, on_refresh);
        if outcome == ActionOutcome::Success {
            match key {
                "enableDeviceSupport" => {
                    self.device.enable_device_support = value;
                    if !value {
                        self.device.enable_agent_device_access = false;
                    }
                }
                "enableAgentDeviceAccess" => self.device.enable_agent_device_access = value,
                _ => {}
            }
        }
        outcome
    }

    pub fn tracker_index(&self, tracker: &str, account_id: Option<&str>) -> Option<usize> {
        let in_primary = self
            .issue_tracker
            .trackers
            .iter()
            .position(|row| row.tracker == tracker && row.account_id.as_deref() == account_id);
        if in_primary.is_some() {
            return in_primary;
        }
        self.issue_tracker
            .accounts
            .iter()
            .position(|row| row.tracker == tracker && row.account_id.as_deref() == account_id)
            .map(|index| index + self.issue_tracker.trackers.len())
    }

    pub fn tracker(&self, index: usize) -> Option<&IssueTrackerConnection> {
        let primary_len = self.issue_tracker.trackers.len();
        if index < primary_len {
            self.issue_tracker.trackers.get(index)
        } else {
            self.issue_tracker.accounts.get(index - primary_len)
        }
    }

    fn tracker_mut(&mut self, index: usize) -> Option<&mut IssueTrackerConnection> {
        let primary_len = self.issue_tracker.trackers.len();
        if index < primary_len {
            self.issue_tracker.trackers.get_mut(index)
        } else {
            self.issue_tracker.accounts.get_mut(index - primary_len)
        }
    }

    pub fn toggle_tracker(&mut self, index: usize) {
        if let Some(tracker) = self.tracker_mut(index) {
            tracker.expanded = !tracker.expanded;
        }
    }

    pub fn set_tracker_base_url_draft(&mut self, index: usize, value: &str) {
        if let Some(tracker) = self.tracker_mut(index) {
            tracker.base_url_draft = value.to_owned();
        }
    }

    pub fn connect_tracker(
        &mut self,
        index: usize,
        token: Option<String>,
        add_account: bool,
        base_url_override: Option<String>,
        on_command: &OnCommand,
        on_refresh: &OnRefresh,
    ) -> ActionOutcome {
        let Some(tracker) = self.tracker(index).cloned() else {
            return ActionOutcome::Interrupted;
        };
        if !self.issue_tracker.can_edit || !self.can_write {
            return ActionOutcome::Interrupted;
        }
        let trimmed_base_url = if add_account {
            base_url_override.unwrap_or_default().trim().to_owned()
        } else {
            tracker.base_url_draft.trim().to_owned()
        };
        if token.is_some() && tracker.requires_base_url && trimmed_base_url.is_empty() {
            if let Some(target) = self.tracker_mut(index) {
                target.failure =
                    Some(copy::ENTER_SERVER_URL_FIRST.replace("{tracker}", &tracker.display_name));
            }
            return ActionOutcome::Failure(copy::REQUEST_FAILED.to_owned());
        }
        let key = format!(
            "tracker:{}:{}",
            tracker.tracker,
            tracker.account_id.as_deref().unwrap_or("")
        );
        let command = IntegrationCommand::ConnectIssueTracker {
            environment_id: self.environment_id.clone(),
            tracker: tracker.tracker.clone(),
            account_id: if add_account {
                None
            } else {
                tracker.account_id.clone()
            },
            token,
            add_account,
            base_url: None.or_else(|| {
                (tracker.requires_base_url && !trimmed_base_url.is_empty())
                    .then(|| trimmed_base_url.clone())
            }),
        };
        if let Some(target) = self.tracker_mut(index) {
            target.busy = true;
            target.failure = None;
        }
        let outcome = self.perform_command(&key, &command, on_command, on_refresh);
        if let Some(target) = self.tracker_mut(index) {
            target.busy = false;
            if let ActionOutcome::Failure(error) = &outcome {
                target.failure = Some(if error.is_empty() {
                    copy::REQUEST_FAILED.to_owned()
                } else {
                    error.clone()
                });
            }
        }
        outcome
    }

    pub fn bind_project(
        &mut self,
        tracker_index: usize,
        project_id: &str,
        scopes: &[String],
        on_command: &OnCommand,
        on_refresh: &OnRefresh,
    ) -> ActionOutcome {
        let Some(tracker) = self.tracker(tracker_index).cloned() else {
            return ActionOutcome::Interrupted;
        };
        if !self.issue_tracker.can_edit || !self.can_write || self.issue_tracker.saving {
            return ActionOutcome::Interrupted;
        }
        let bindings = self.issue_tracker.all_bindings();
        let current = self
            .issue_tracker
            .picks
            .get(project_id)
            .cloned()
            .unwrap_or_else(|| {
                bound_issue_tracker_scopes(
                    &tracker.tracker,
                    tracker.account_id.as_deref(),
                    bindings.get(project_id),
                )
            });
        let binding = issue_tracker_binding_for(
            &tracker.tracker,
            tracker.account_id.as_deref(),
            &current,
            scopes,
        );
        let previous_pick = self.issue_tracker.picks.get(project_id).cloned();
        let next_pick = bound_issue_tracker_scopes(
            &tracker.tracker,
            tracker.account_id.as_deref(),
            binding.as_ref(),
        );
        self.issue_tracker
            .picks
            .insert(project_id.to_owned(), next_pick);
        self.issue_tracker.saving = true;
        let command = IntegrationCommand::BindIssueTrackerProject {
            environment_id: self.environment_id.clone(),
            project_id: project_id.to_owned(),
            tracker: tracker.tracker.clone(),
            account_id: tracker.account_id.clone(),
            binding: binding.clone(),
        };
        let outcome = self.perform_command(
            &format!("bind:{project_id}:{}", tracker.tracker),
            &command,
            on_command,
            on_refresh,
        );
        if outcome == ActionOutcome::Success {
            match &binding {
                Some(binding) => {
                    if tracker.account_id.is_some() {
                        self.issue_tracker
                            .account_bindings
                            .insert(project_id.to_owned(), binding.clone());
                    } else {
                        self.issue_tracker
                            .bindings
                            .insert(project_id.to_owned(), binding.clone());
                    }
                }
                None => {
                    if tracker.account_id.is_some() {
                        self.issue_tracker.account_bindings.remove(project_id);
                    } else {
                        self.issue_tracker.bindings.remove(project_id);
                    }
                }
            }
        } else {
            match previous_pick {
                Some(pick) => {
                    self.issue_tracker.picks.insert(project_id.to_owned(), pick);
                }
                None => {
                    self.issue_tracker.picks.remove(project_id);
                }
            }
        }
        self.issue_tracker.saving = false;
        outcome
    }
}

/// Port of `visible_row_range` for long tracker lists: only rows near the viewport draw.
pub fn visible_row_range(scroll_top: f32, viewport_height: f32, total_rows: usize) -> Range<usize> {
    if total_rows == 0 {
        return 0..0;
    }
    let top = (scroll_top - INTEGRATION_OVERSCAN_PX).max(0.0);
    let bottom = (scroll_top + viewport_height + INTEGRATION_OVERSCAN_PX).max(0.0);
    let first = ((top / ESTIMATED_INTEGRATION_ROW_PX).floor() as usize).min(total_rows);
    let last = ((bottom / ESTIMATED_INTEGRATION_ROW_PX).ceil() as usize).min(total_rows);
    if last <= first {
        first..first
    } else {
        first..last
    }
}

pub struct IntegrationsScreen {
    theme: Theme,
    model: IntegrationsModel,
    on_command: OnCommand,
    on_refresh: OnRefresh,
    scroll_top: f32,
    viewport_height: f32,
}

impl IntegrationsScreen {
    pub fn new(
        theme: Theme,
        model: IntegrationsModel,
        on_command: OnCommand,
        on_refresh: OnRefresh,
    ) -> Self {
        Self {
            theme,
            model,
            on_command,
            on_refresh,
            scroll_top: 0.0,
            viewport_height: 720.0,
        }
    }

    pub fn model(&self) -> &IntegrationsModel {
        &self.model
    }

    pub fn scroll_to(&mut self, scroll_top: f32) {
        self.scroll_top = scroll_top.max(0.0);
    }

    pub fn scroll_by(&mut self, delta: f32) {
        self.scroll_top = (self.scroll_top + delta).max(0.0);
    }

    fn browser_cycle(
        &mut self,
        id: &str,
        label: &str,
        current: &str,
        key: &str,
        next_value: Value,
        cx: &mut Context<Self>,
    ) -> Button {
        let command = self.on_command.clone();
        let refresh = self.on_refresh.clone();
        let key_owned = key.to_owned();
        Button::new(id.to_owned())
            .label(current.to_owned())
            .variant(ButtonVariant::Outline)
            .size(ButtonSize::Sm)
            .tooltip(label.to_owned())
            .on_click(
                cx.listener(move |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                    let outcome = this.model.update_browser(
                        &key_owned,
                        next_value.clone(),
                        &command,
                        &refresh,
                    );
                    if outcome == ActionOutcome::Interrupted && this.model.can_write {
                        // An invalid or pending change leaves the model unchanged.
                    }
                    cx.notify();
                }),
            )
    }
}

impl Render for IntegrationsScreen {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme.clone();
        let mut page = SettingsPageContainer::new("settings-integrations-page");

        if self.model.is_loading
            || self.model.disconnected
            || self.model.error.is_some()
            || !self.model.can_read
        {
            let (title, description, loading) = if self.model.is_loading {
                (
                    copy::ISSUE_TRACKERS.to_owned(),
                    copy::CHECKING.to_owned(),
                    true,
                )
            } else {
                (
                    copy::ISSUE_TRACKERS.to_owned(),
                    self.model
                        .error
                        .clone()
                        .unwrap_or_else(|| copy::ONLY_DESKTOP.to_owned()),
                    false,
                )
            };
            let mut row = SettingsRow::new("integrations-state", title).description(description);
            if loading {
                row = row.control(
                    Spinner::new("integrations-loading")
                        .size(SpinnerSize::Sm)
                        .tone(SpinnerTone::Muted),
                );
            }
            page =
                page.child(SettingsSection::new("integrations", copy::ISSUE_TRACKERS).child(row));
        } else {
            let mut agent_section =
                SettingsSection::new(copy::AGENT_ACCESS, copy::AGENT_ACCESS).icon(IconName::Bot);
            let access_description = if self.model.project_scope {
                copy::AGENT_BROWSER_ACCESS_PROJECT_DESCRIPTION
            } else {
                copy::AGENT_BROWSER_ACCESS_DESCRIPTION
            };
            agent_section = agent_section.child(
                SettingsRow::new("agent-browser-access", copy::AGENT_BROWSER_ACCESS)
                    .description(access_description)
                    .control(
                        Switch::new("agent-browser-access-switch")
                            .size(SwitchSize::Default)
                            .checked(self.model.browser.enable_agent_browser_access)
                            .aria_label(copy::AGENT_BROWSER_ACCESS)
                            .on_change(cx.listener(
                                move |this: &mut Self, checked: &bool, _, cx| {
                                    let checked = *checked;
                                    let _ = this.model.update_browser(
                                        "enableAgentBrowserAccess",
                                        Value::Bool(checked),
                                        &this.on_command.clone(),
                                        &this.on_refresh.clone(),
                                    );
                                    cx.notify();
                                },
                            )),
                    ),
            );
            page = page.child(agent_section);

            let mut browsing =
                SettingsSection::new(copy::SEARCH_BROWSER, copy::BROWSING).icon(IconName::Globe);
            let browser = self.model.browser.clone();
            let viewport_row = SettingsRow::new("browser-viewport", copy::DEFAULT_VIEWPORT)
                .description(copy::VIEWPORT_DESCRIPTION)
                .control(self.browser_cycle(
                    "browser-viewport-cycle",
                    copy::DEFAULT_VIEWPORT,
                    &browser.viewport.select_label(),
                    "browserDefaultViewport",
                    serde_json::json!({ "_tag": "fill" }),
                    cx,
                ));
            browsing = browsing.child(viewport_row);
            let zoom_row = SettingsRow::new("browser-zoom", copy::DEFAULT_ZOOM)
                .description(copy::ZOOM_DESCRIPTION)
                .control(self.browser_cycle(
                    "browser-zoom-cycle",
                    copy::DEFAULT_ZOOM,
                    &zoom_label(browser.zoom),
                    "browserDefaultZoomFactor",
                    serde_json::json!(1.0),
                    cx,
                ));
            browsing = browsing.child(zoom_row);
            let appearance_row = SettingsRow::new("browser-appearance", copy::DEFAULT_APPEARANCE)
                .description(copy::APPEARANCE_DESCRIPTION)
                .control(self.browser_cycle(
                    "browser-appearance-cycle",
                    copy::DEFAULT_APPEARANCE,
                    &browser.appearance_label(),
                    "browserDefaultAppearance",
                    serde_json::json!("system"),
                    cx,
                ));
            browsing = browsing.child(appearance_row);
            let link_row = SettingsRow::new("browser-link-target", copy::OPEN_LINKS_IN)
                .description(copy::LINK_TARGET_DESCRIPTION)
                .control(self.browser_cycle(
                    "browser-link-target-cycle",
                    copy::OPEN_LINKS_IN,
                    &browser.link_target_label(),
                    "browserLinkTarget",
                    serde_json::json!("system"),
                    cx,
                ));
            browsing = browsing.child(link_row);
            let search_row = SettingsRow::new("browser-search-engine", copy::SEARCH_ENGINE)
                .description(copy::SEARCH_ENGINE_DESCRIPTION)
                .control(self.browser_cycle(
                    "browser-search-engine-cycle",
                    copy::SEARCH_ENGINE,
                    &browser.search_engine_label(),
                    "browserSearchEngine",
                    serde_json::json!("duckduckgo"),
                    cx,
                ));
            browsing = browsing.child(search_row);
            if browser.search_engine == "custom" {
                let status = if is_valid_search_url_template(&browser.custom_search_url) {
                    String::new()
                } else {
                    copy::CUSTOM_SEARCH_INVALID.to_owned()
                };
                browsing = browsing.child(
                    SettingsRow::new("browser-custom-search", copy::CUSTOM_SEARCH_URL)
                        .description(copy::CUSTOM_SEARCH_HELP)
                        .status(status)
                        .control(
                            Button::new("browser-custom-search-value")
                                .label(if browser.custom_search_url.is_empty() {
                                    "https://example.com/search?q=%s".to_owned()
                                } else {
                                    browser.custom_search_url.clone()
                                })
                                .variant(ButtonVariant::Outline)
                                .size(ButtonSize::Sm),
                        ),
                );
            }
            let auto_show_row = SettingsRow::new("browser-auto-show", copy::AUTO_SHOW_PREVIEW)
                .description(copy::AUTO_SHOW_PREVIEW_DESCRIPTION)
                .control(
                    Switch::new("browser-auto-show-switch")
                        .checked(browser.auto_show_floating_preview)
                        .disabled(!self.model.desktop)
                        .aria_label(copy::AUTO_SHOW_PREVIEW)
                        .on_change(cx.listener(|this: &mut Self, checked: &bool, _, cx| {
                            let checked = *checked;
                            let _ = this.model.update_browser(
                                "browserAutoShowFloatingPreview",
                                Value::Bool(checked),
                                &this.on_command.clone(),
                                &this.on_refresh.clone(),
                            );
                            cx.notify();
                        })),
                );
            browsing = browsing.child(auto_show_row);
            let sleep_row = SettingsRow::new("browser-sleep", copy::SLEEP_HIDDEN_TABS)
                .description(copy::SLEEP_DESCRIPTION)
                .control(
                    Button::new("browser-sleep-value")
                        .label(BrowserSettings::sleep_label(browser.sleep_after_minutes))
                        .variant(ButtonVariant::Outline)
                        .size(ButtonSize::Sm),
                );
            browsing = browsing.child(sleep_row);
            let pr_row = SettingsRow::new("pull-request-links", copy::OPEN_PR_LINKS)
                .description(copy::OPEN_PR_LINKS_DESCRIPTION)
                .control(
                    Switch::new("pull-request-links-switch")
                        .checked(browser.pull_request_links_open_in_app)
                        .aria_label(copy::OPEN_PR_LINKS)
                        .on_change(cx.listener(|this: &mut Self, checked: &bool, _, cx| {
                            let checked = *checked;
                            let _ = this.model.update_browser(
                                "pullRequestLinksOpenInApp",
                                Value::Bool(checked),
                                &this.on_command.clone(),
                                &this.on_refresh.clone(),
                            );
                            cx.notify();
                        })),
                );
            browsing = browsing.child(pr_row);
            page = page.child(browsing);

            let mut recordings =
                SettingsSection::new(copy::SEARCH_BROWSER_RECORDINGS, copy::RECORDINGS)
                    .icon(IconName::Folder);
            recordings = recordings
                .child(
                    SettingsRow::new("browser-recording-settings", copy::FRAME_RATE)
                        .description(copy::FRAME_RATE_DESCRIPTION)
                        .status(format!("{} fps", browser.recording_frame_rate)),
                )
                .child(
                    SettingsRow::new("browser-recording-keys", copy::SHOW_KEY_PRESSES).control(
                        Switch::new("browser-recording-keys-switch")
                            .checked(browser.recording_show_key_presses)
                            .size(SwitchSize::Sm)
                            .aria_label(copy::SHOW_KEY_PRESSES)
                            .on_change(cx.listener(|this: &mut Self, checked: &bool, _, cx| {
                                let checked = *checked;
                                let _ = this.model.update_browser(
                                    "browserRecordingShowKeyPresses",
                                    Value::Bool(checked),
                                    &this.on_command.clone(),
                                    &this.on_refresh.clone(),
                                );
                                cx.notify();
                            })),
                    ),
                )
                .child(
                    SettingsRow::new("browser-recording-mouse", copy::SHOW_MOUSE_PRESSES)
                        .description(copy::MOUSE_PRESSES_DESCRIPTION)
                        .control(
                            Switch::new("browser-recording-mouse-switch")
                                .checked(browser.recording_show_mouse_presses)
                                .size(SwitchSize::Sm)
                                .aria_label(copy::SHOW_MOUSE_PRESSES)
                                .on_change(cx.listener(
                                    |this: &mut Self, checked: &bool, _, cx| {
                                        let checked = *checked;
                                        let _ = this.model.update_browser(
                                            "browserRecordingShowMousePresses",
                                            Value::Bool(checked),
                                            &this.on_command.clone(),
                                            &this.on_refresh.clone(),
                                        );
                                        cx.notify();
                                    },
                                )),
                        ),
                );
            page = page.child(recordings);

            let mut devices = SettingsSection::new("devices", copy::DEVICES).icon(IconName::Cpu);
            devices = devices.child(
                SettingsRow::new("device-hub", copy::DEVICE_HUB).control(
                    Switch::new("device-hub-switch")
                        .checked(self.model.device.enable_device_support)
                        .disabled(!self.model.device.can_configure)
                        .aria_label(copy::DEVICE_HUB)
                        .on_change(cx.listener(|this: &mut Self, checked: &bool, _, cx| {
                            let checked = *checked;
                            let _ = this.model.update_device(
                                "enableDeviceSupport",
                                checked,
                                &this.on_command.clone(),
                                &this.on_refresh.clone(),
                            );
                            cx.notify();
                        })),
                ),
            );
            devices = devices.child(
                SettingsRow::new("agent-device-access", copy::AGENT_DEVICE_ACCESS).control(
                    Switch::new("agent-device-access-switch")
                        .checked(self.model.device.enable_agent_device_access)
                        .disabled(
                            !self.model.device.can_configure
                                || !self.model.device.enable_device_support,
                        )
                        .aria_label(copy::AGENT_DEVICE_ACCESS)
                        .on_change(cx.listener(|this: &mut Self, checked: &bool, _, cx| {
                            let checked = *checked;
                            let _ = this.model.update_device(
                                "enableAgentDeviceAccess",
                                checked,
                                &this.on_command.clone(),
                                &this.on_refresh.clone(),
                            );
                            cx.notify();
                        })),
                ),
            );
            page = page.child(devices);

            let issue_state = self.model.issue_tracker.view_state();
            match issue_state {
                IssueTrackerViewState::Loading => {
                    let row = SettingsRow::new("issue-trackers-loading", copy::ISSUE_TRACKERS)
                        .control(
                            div().flex().flex_col().gap_2().child(
                                Skeleton::new("issue-trackers-skeleton")
                                    .shape(SkeletonShape::Block)
                                    .size(px(240.), px(16.)),
                            ),
                        );
                    page = page.child(
                        SettingsSection::new(copy::SEARCH_ISSUE_TRACKERS, copy::ISSUE_TRACKERS)
                            .child(row),
                    );
                }
                IssueTrackerViewState::Empty => {}
                IssueTrackerViewState::Failed
                | IssueTrackerViewState::NoPermission
                | IssueTrackerViewState::Disconnected => {
                    let description = self
                        .model
                        .issue_tracker
                        .error
                        .clone()
                        .unwrap_or_else(|| copy::REQUEST_FAILED.to_owned());
                    let on_refresh = Arc::clone(&self.on_refresh);
                    let row = SettingsRow::new(
                        "issue-trackers-state",
                        copy::COULD_NOT_LOAD_ISSUE_TRACKERS,
                    )
                    .description(description)
                    .control(
                        Button::new("issue-trackers-retry")
                            .label(copy::RETRY)
                            .variant(ButtonVariant::Outline)
                            .size(ButtonSize::Xs)
                            .on_click(cx.listener(
                                move |_: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                                    on_refresh();
                                    cx.notify();
                                },
                            )),
                    );
                    page = page.child(
                        SettingsSection::new(copy::SEARCH_ISSUE_TRACKERS, copy::ISSUE_TRACKERS)
                            .child(row),
                    );
                }
                IssueTrackerViewState::Ready => {
                    let rows = self.model.tracker_rows();
                    let range =
                        visible_row_range(self.scroll_top, self.viewport_height, rows.len());
                    let mut section =
                        SettingsSection::new(copy::SEARCH_ISSUE_TRACKERS, copy::ISSUE_TRACKERS)
                            .icon(IconName::Settings);
                    for (index, row_data) in rows.into_iter().enumerate() {
                        if !range.contains(&index) {
                            continue;
                        }
                        let tracker = row_data.tracker;
                        let mut row = SettingsRow::new(
                            format!("issue-tracker-{}", tracker.tracker),
                            tracker.display_name.clone(),
                        )
                        .description(row_data.summary.clone());
                        if tracker.workspace.is_some() {
                            row = row.status(tracker.workspace.clone().unwrap_or_default());
                        }
                        if tracker.rejected() {
                            row = row.status(copy::CREDENTIAL_REJECTED);
                        }
                        if let Some(failure) = &tracker.failure {
                            row = row.status(failure.clone());
                        }
                        if let Some(index) = self
                            .model
                            .tracker_index(&tracker.tracker, tracker.account_id.as_deref())
                        {
                            let toggle = IconButton::new(
                                format!("issue-tracker-toggle-{index}"),
                                if tracker.expanded {
                                    IconName::ChevronUp
                                } else {
                                    IconName::ChevronDown
                                },
                            )
                            .label(copy::TOGGLE_DETAILS.replace("{tracker}", &tracker.display_name))
                            .variant(ButtonVariant::GhostMuted)
                            .size(ButtonSize::IconXs)
                            .on_click(cx.listener(
                                move |this: &mut Self, _: &ClickEvent, _: &mut Window, cx| {
                                    this.model.toggle_tracker(index);
                                    cx.notify();
                                },
                            ));
                            let mut controls = div().flex().items_center().gap_2();
                            if tracker.rejected() {
                                controls = controls.child(
                                    Badge::new(
                                        format!("issue-tracker-rejected-{}", tracker.tracker),
                                        copy::CREDENTIAL_REJECTED,
                                    )
                                    .variant(BadgeVariant::Destructive)
                                    .size(crate::ui::BadgeSize::Sm),
                                );
                            }
                            if row_data.usable {
                                let connect_index = index;
                                controls = controls.child(
                                    IconButton::new(
                                        format!("issue-tracker-disconnect-{connect_index}"),
                                        IconName::Close,
                                    )
                                    .label(
                                        copy::DISCONNECT
                                            .replace("{tracker}", &tracker.display_name),
                                    )
                                    .tooltip(
                                        copy::DISCONNECT
                                            .replace("{tracker}", &tracker.display_name),
                                    )
                                    .variant(ButtonVariant::GhostDestructive)
                                    .size(ButtonSize::IconSm)
                                    .disabled(tracker.busy || !self.model.issue_tracker.can_edit)
                                    .on_click(cx.listener(
                                        move |this: &mut Self,
                                              _: &ClickEvent,
                                              _: &mut Window,
                                              cx| {
                                            let _ = this.model.connect_tracker(
                                                connect_index,
                                                None,
                                                false,
                                                None,
                                                &this.on_command.clone(),
                                                &this.on_refresh.clone(),
                                            );
                                            cx.notify();
                                        },
                                    )),
                                );
                            }
                            row = row.control(controls.child(toggle));
                        }
                        section = section.child(row);
                    }
                    page = page.child(section);
                }
            }
        }

        let mut root = div()
            .id("settings-integrations")
            .size_full()
            .bg(theme.colors.background)
            .text_color(theme.colors.foreground)
            .text_size(theme.typography.interface_size)
            .child(
                div()
                    .max_w(px(780.0))
                    .mx_auto()
                    .p_8()
                    .flex()
                    .flex_col()
                    .gap_6()
                    .child(page),
            );
        if !self.model.toasts.is_empty() {
            let mut stack = ToastStack::new("integrations-toasts", ToastPosition::BottomRight);
            for toast in &self.model.toasts {
                stack = stack.toast(toast.clone());
            }
            root = root.child(stack);
        }
        root
    }
}

/// Opens a window showing the recorded Settings â†’ Integrations screen.
pub fn open_screen(
    cx: &mut App,
    theme: Theme,
    model: IntegrationsModel,
    on_command: OnCommand,
    on_refresh: OnRefresh,
) -> Task<Result<(AnyWindowHandle, Entity<IntegrationsScreen>)>> {
    gpui_kit::open_window(WindowOptions::default(), cx, move |_, cx| {
        let theme = theme.clone();
        crate::theme::apply_to_gpui_kit(&theme, cx);
        let model = model.clone();
        let on_command = Arc::clone(&on_command);
        let on_refresh = Arc::clone(&on_refresh);
        cx.new(move |_| IntegrationsScreen::new(theme, model, on_command, on_refresh))
    })
}

/// The screen is written against recorded data. It opens the web app until it reads the server.
pub const SCREEN_ID: &str = "S15";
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
