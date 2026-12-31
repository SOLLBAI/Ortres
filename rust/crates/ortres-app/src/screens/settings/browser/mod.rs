//! Settings → Browser: `BrowserSettingsPanel` and the rules of `BrowserImportWizard.tsx`. Cookie
//! import is not implemented. The desktop-only rows are unavailable on the web client, as in the
//! panel. State is recorded fixture data and mutations are one callback.

pub mod strings;
mod view;

use std::sync::Arc;

use gpui_kit::*;
use serde_json::{Value, json};

use crate::theme::Theme;

pub use strings as copy;
pub use view::BrowserScreen;

type OnMutation = Arc<dyn Fn(&[(&str, Value)]) + Send + Sync>;

#[derive(Clone, Debug, PartialEq)]
pub struct BrowserProfile {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum LoadState {
    Loading,
    Failed,
    Disconnected,
    NoPermission,
    Ready,
}

#[derive(Clone, Debug, PartialEq)]
pub struct BrowserModel {
    pub state: LoadState,
    pub desktop: bool,
    pub can_write: bool,
    pub agent_browser_access: bool,
    pub profiles: Vec<BrowserProfile>,
    pub default_profile_id: String,
    pub link_target: String,
    pub auto_show_floating_preview: bool,
    pub sleep_after_minutes: u32,
    pub search_engine: String,
    pub custom_search_url: String,
    pub viewport: Viewport,
    pub advanced_open: bool,
    pub default_zoom: f32,
    pub appearance: String,
    pub recording_frame_rate: u32,
    pub recording_show_key_presses: bool,
    pub recording_show_mouse_presses: bool,
    pub import_source_profiles: Vec<ImportProfile>,
    pub import_target_profiles: Vec<BrowserProfile>,
    pub wizard_step: WizardStep,
    pub wizard_target: TargetSelection,
    pub busy: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ImportProfile {
    pub id: String,
    pub name: String,
    pub directory: String,
    pub cookie_count: Option<u32>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum TargetSelection {
    New,
    Existing(String),
}

#[derive(Clone, Debug, PartialEq)]
pub enum WizardStep {
    Quit,
    FullDiskAccess {
        resume: AccessResume,
        checked: bool,
    },
    Configure,
    Checking {
        check: CheckKind,
    },
    Importing,
    Done {
        imported: u32,
        skipped: u32,
        skipped_domains: Vec<String>,
        target_name: String,
    },
    Blocked {
        reason: String,
        message: Option<String>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccessResume {
    Configure,
    Import,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CheckKind {
    Browser,
    FullDiskAccess,
}

impl Default for BrowserModel {
    fn default() -> Self {
        Self {
            state: LoadState::Ready,
            desktop: true,
            can_write: true,
            agent_browser_access: true,
            profiles: built_in_profiles(Vec::new()),
            default_profile_id: DEFAULT_PROFILE_ID.to_owned(),
            link_target: "system".to_owned(),
            auto_show_floating_preview: true,
            sleep_after_minutes: 10,
            search_engine: "duckduckgo".to_owned(),
            custom_search_url: String::new(),
            viewport: Viewport::Fill,
            advanced_open: false,
            default_zoom: 1.0,
            appearance: "system".to_owned(),
            recording_frame_rate: 30,
            recording_show_key_presses: false,
            recording_show_mouse_presses: false,
            import_source_profiles: Vec::new(),
            import_target_profiles: Vec::new(),
            wizard_step: WizardStep::Configure,
            wizard_target: TargetSelection::New,
            busy: None,
        }
    }
}

impl BrowserModel {
    pub fn from_fixture(value: &Value) -> Self {
        let settings = value.get("settings").cloned().unwrap_or_else(|| json!({}));
        let text = |key: &str, fallback: &str| {
            settings
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or(fallback)
                .to_owned()
        };
        let flag = |key: &str, fallback: bool| {
            settings
                .get(key)
                .and_then(Value::as_bool)
                .unwrap_or(fallback)
        };
        let profiles = |value: Option<&Value>| {
            value
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .map(|item| BrowserProfile {
                            id: item
                                .get("id")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned(),
                            name: item
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned(),
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        let state = match value.get("connection").and_then(Value::as_str) {
            Some("loading") => LoadState::Loading,
            Some("failed") => LoadState::Failed,
            Some("disconnected") => LoadState::Disconnected,
            _ if value.get("canManageAccess").and_then(Value::as_bool) == Some(false) => {
                LoadState::NoPermission
            }
            _ => LoadState::Ready,
        };
        let import_source_profiles = value
            .get("importSource")
            .and_then(|source| source.get("profiles"))
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .map(|item| ImportProfile {
                        id: item
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        name: item
                            .get("name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        directory: item
                            .get("directory")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .to_owned(),
                        cookie_count: item
                            .get("cookieCount")
                            .and_then(Value::as_u64)
                            .map(|count| count as u32),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let import_target_profiles = profiles(value.get("importTargetProfiles"));
        Self {
            state,
            desktop: value
                .get("desktop")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            can_write: value
                .get("canWrite")
                .and_then(Value::as_bool)
                .unwrap_or(true),
            agent_browser_access: flag("enableAgentBrowserAccess", true),
            profiles: built_in_profiles(profiles(settings.get("browserProfiles"))),
            default_profile_id: text("browserDefaultProfileId", DEFAULT_PROFILE_ID),
            custom_search_url: text("browserCustomSearchUrl", ""),
            viewport: settings
                .get("browserDefaultViewport")
                .map_or(Viewport::Fill, Viewport::from_value),
            link_target: text("browserLinkTarget", "system"),
            auto_show_floating_preview: flag("browserAutoShowFloatingPreview", true),
            sleep_after_minutes: settings
                .get("browserSleepAfterMinutes")
                .and_then(Value::as_u64)
                .unwrap_or(10) as u32,
            search_engine: text("browserSearchEngine", "duckduckgo"),
            default_zoom: settings
                .get("browserDefaultZoomFactor")
                .and_then(Value::as_f64)
                .unwrap_or(1.0) as f32,
            appearance: text("browserDefaultAppearance", "system"),
            recording_frame_rate: settings
                .get("browserRecordingFrameRate")
                .and_then(Value::as_u64)
                .unwrap_or(30) as u32,
            recording_show_key_presses: flag("browserRecordingShowKeyPresses", false),
            recording_show_mouse_presses: flag("browserRecordingShowMousePresses", false),
            import_source_profiles,
            import_target_profiles,
            ..Self::default()
        }
    }

    pub fn recorded() -> Self {
        Self::from_fixture(&serde_json::from_str(include_str!("fixture.json")).unwrap_or(json!({})))
    }

    pub fn can_mutate(&self) -> bool {
        self.state == LoadState::Ready && self.can_write
    }

    pub fn mutate(&mut self, changes: &[(&str, Value)], on_mutation: &OnMutation) {
        if !self.can_mutate() {
            return;
        }
        for (key, value) in changes {
            let text = value.as_str().map(str::to_owned);
            let number = value.as_u64().map(|number| number as u32);
            let flag = value.as_bool();
            match *key {
                "enableAgentBrowserAccess" => set(&mut self.agent_browser_access, flag),
                "browserAutoShowFloatingPreview" => {
                    set(&mut self.auto_show_floating_preview, flag);
                }
                "browserSleepAfterMinutes" => set(&mut self.sleep_after_minutes, number),
                "browserRecordingShowKeyPresses" => {
                    set(&mut self.recording_show_key_presses, flag);
                }
                "browserRecordingShowMousePresses" => {
                    set(&mut self.recording_show_mouse_presses, flag);
                }
                "browserRecordingFrameRate" => set(&mut self.recording_frame_rate, number),
                "browserLinkTarget" => set(&mut self.link_target, text),
                "browserSearchEngine" => set(&mut self.search_engine, text),
                "browserCustomSearchUrl" => set(&mut self.custom_search_url, text),
                "browserDefaultProfileId" => set(&mut self.default_profile_id, text),
                "browserDefaultAppearance" => set(&mut self.appearance, text),
                "browserDefaultViewport" => self.viewport = Viewport::from_value(value),
                "browserDefaultZoomFactor" => set(
                    &mut self.default_zoom,
                    value.as_f64().map(|zoom| zoom as f32),
                ),
                _ => {}
            }
        }
        on_mutation(changes);
    }

    /// Opens the web app on the browser import page; native cookie import is not implemented.
    pub fn import_wizard_step(&self) -> &WizardStep {
        &self.wizard_step
    }

    /// `initialTargetSelection` from `browserImportWizard.logic.ts`.
    pub fn initial_target_selection(
        can_create_profile: bool,
        targets: &[BrowserProfile],
    ) -> TargetSelection {
        if can_create_profile {
            return TargetSelection::New;
        }
        match targets.first() {
            Some(first) => TargetSelection::Existing(first.id.clone()),
            None => TargetSelection::New,
        }
    }

    /// `resolveWizardTarget`.
    pub fn resolve_target(
        &self,
        selection: &TargetSelection,
        new_profile_id: &str,
        targets: &[BrowserProfile],
    ) -> Option<WizardTarget> {
        match selection {
            TargetSelection::New => Some(WizardTarget {
                profile_id: new_profile_id.to_owned(),
                name: None,
            }),
            TargetSelection::Existing(id) => {
                targets
                    .iter()
                    .find(|profile| &profile.id == id)
                    .map(|profile| WizardTarget {
                        profile_id: profile.id.clone(),
                        name: Some(profile.name.clone()),
                    })
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct WizardTarget {
    pub profile_id: String,
    pub name: Option<String>,
}

fn set<T>(field: &mut T, value: Option<T>) {
    if let Some(value) = value {
        *field = value;
    }
}

pub const DEFAULT_PROFILE_ID: &str = "default";
const INCOGNITO_PROFILE_ID: &str = "incognito";

/// `resolveBrowserProfiles`: the built-in profiles, then the user's own.
fn built_in_profiles(own: Vec<BrowserProfile>) -> Vec<BrowserProfile> {
    let built_in = |id: &str, name: &str| BrowserProfile {
        id: id.to_owned(),
        name: name.to_owned(),
    };
    let mut profiles = vec![
        built_in(DEFAULT_PROFILE_ID, copy::DEFAULT),
        built_in(INCOGNITO_PROFILE_ID, copy::INCOGNITO),
    ];
    for profile in own {
        if !profiles.iter().any(|known| known.id == profile.id) {
            profiles.push(profile);
        }
    }
    profiles
}

/// `PREVIEW_VIEWPORT_PRESETS`: id, name, width and height.
pub const VIEWPORT_PRESETS: &[(&str, &str, u32, u32)] = &[
    ("iphone-se", "iPhone SE", 375, 667),
    ("iphone-xr", "iPhone XR", 414, 896),
    ("iphone-12-pro", "iPhone 12 Pro", 390, 844),
    ("iphone-14-pro-max", "iPhone 14 Pro Max", 430, 932),
    ("pixel-7", "Pixel 7", 412, 915),
    ("samsung-galaxy-s8-plus", "Samsung Galaxy S8+", 360, 740),
    (
        "samsung-galaxy-s20-ultra",
        "Samsung Galaxy S20 Ultra",
        412,
        915,
    ),
    ("ipad-mini", "iPad Mini", 768, 1024),
    ("ipad-air", "iPad Air", 820, 1180),
    ("ipad-pro", "iPad Pro", 1024, 1366),
    ("surface-pro-7", "Surface Pro 7", 912, 1368),
    ("surface-duo", "Surface Duo", 540, 720),
    ("galaxy-z-fold-5", "Galaxy Z Fold 5", 344, 882),
    ("asus-zenbook-fold", "Asus Zenbook Fold", 853, 1280),
    ("samsung-galaxy-a51-71", "Samsung Galaxy A51/71", 412, 914),
    ("nest-hub", "Nest Hub", 1024, 600),
    ("nest-hub-max", "Nest Hub Max", 1280, 800),
];

/// The smallest and largest side, and the largest area, a viewport may have.
const VIEWPORT_SIDE: std::ops::RangeInclusive<u32> = 240..=3840;
const VIEWPORT_MAX_AREA: u32 = 3840 * 2160;

/// `browserDefaultViewport`.
#[derive(Clone, Debug, PartialEq)]
pub enum Viewport {
    Fill,
    Sized {
        preset: Option<String>,
        width: u32,
        height: u32,
    },
}

impl Viewport {
    pub fn from_value(value: &Value) -> Self {
        let side = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_u64)
                .map(|side| side as u32)
        };
        match (side("width"), side("height")) {
            (Some(width), Some(height)) => Self::Sized {
                preset: value
                    .get("presetId")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
                width,
                height,
            },
            _ => Self::Fill,
        }
    }

    pub fn to_value(&self) -> Value {
        match self {
            Self::Fill => json!({ "_tag": "fill" }),
            Self::Sized {
                preset: Some(preset),
                width,
                height,
            } => json!({ "_tag": "preset", "width": width, "height": height, "presetId": preset }),
            Self::Sized { width, height, .. } => {
                json!({ "_tag": "freeform", "width": width, "height": height })
            }
        }
    }

    /// The value of the menu: `fill`, `responsive` or a preset's id.
    pub fn selection(&self) -> &str {
        match self {
            Self::Fill => "fill",
            Self::Sized { preset, .. } => preset.as_deref().unwrap_or("responsive"),
        }
    }

    pub fn size(&self) -> Option<(u32, u32)> {
        match self {
            Self::Fill => None,
            Self::Sized { width, height, .. } => Some((*width, *height)),
        }
    }

    /// What picking `selection` in the menu stores.
    pub fn picked(&self, selection: &str) -> Option<Self> {
        if selection == "fill" {
            return Some(Self::Fill);
        }
        if selection == "responsive" {
            let (width, height) = self.size().unwrap_or((1280, 800));
            return Some(Self::Sized {
                preset: None,
                width,
                height,
            });
        }
        VIEWPORT_PRESETS
            .iter()
            .find(|(id, ..)| *id == selection)
            .map(|(id, _, width, height)| Self::Sized {
                preset: Some((*id).to_owned()),
                width: *width,
                height: *height,
            })
    }

    /// A freeform size, or nothing when a side or the area is out of range.
    pub fn freeform(width: u32, height: u32) -> Option<Self> {
        (VIEWPORT_SIDE.contains(&width)
            && VIEWPORT_SIDE.contains(&height)
            && width * height <= VIEWPORT_MAX_AREA)
            .then_some(Self::Sized {
                preset: None,
                width,
                height,
            })
    }
}

/// `isValidSearchUrlTemplate`.
pub fn is_search_url_template(url: &str) -> bool {
    (url.starts_with("https://") || url.starts_with("http://")) && url.contains("%s")
}

/// `canCloseWizard`.
pub fn can_close_wizard(step: &WizardStep) -> bool {
    !matches!(step, WizardStep::Importing)
}

/// `initialWizardStep`.
pub fn initial_wizard_step(unavailable: Option<&str>, profile_count: usize) -> WizardStep {
    match unavailable {
        Some("browserRunning") => WizardStep::Quit,
        Some("needsFullDiskAccess") => WizardStep::FullDiskAccess {
            resume: AccessResume::Configure,
            checked: false,
        },
        Some(reason) => WizardStep::Blocked {
            reason: reason.to_owned(),
            message: None,
        },
        None if profile_count == 0 => WizardStep::Blocked {
            reason: "unknownSourceProfile".to_owned(),
            message: None,
        },
        None => WizardStep::Configure,
    }
}

/// `isRetryableReason`.
pub fn is_retryable_reason(reason: &str) -> bool {
    matches!(
        reason,
        "needsKeychainApproval"
            | "keychainItemMissing"
            | "keychainUnavailable"
            | "readFailed"
            | "sessionUnavailable"
            | "profileNotSaved"
    )
}

/// `formatSkippedDomains`.
pub fn format_skipped_domains(domains: &[String]) -> String {
    match domains {
        [] => String::new(),
        [one] => one.clone(),
        [first, second] => format!("{first} and {second}"),
        [first, second, third] => format!("{first}, {second} and {third}"),
        _ => format!(
            "{}, {}, {} and {} more",
            domains[0],
            domains[1],
            domains[2],
            domains.len() - 3
        ),
    }
}

pub fn open_screen(
    cx: &mut App,
    theme: Theme,
    model: BrowserModel,
    on_mutation: OnMutation,
) -> Task<Result<(AnyWindowHandle, Entity<BrowserScreen>)>> {
    gpui_kit::open_window(WindowOptions::default(), cx, move |_, cx| {
        let theme = theme.clone();
        let model = model.clone();
        let on_mutation = Arc::clone(&on_mutation);
        cx.new(move |_| BrowserScreen::new(theme, model, on_mutation))
    })
}

/// The screen is written against recorded data. It opens the web app until it reads the server.
pub const SCREEN_ID: &str = "S9";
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
